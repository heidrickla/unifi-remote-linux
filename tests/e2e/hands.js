// The person at the computer, for the tests of screen sharing: reads our windows as a screen reader
// does, presses their buttons the way it does, and has a mouse and a keyboard of its own through
// Mutter. Takes one command a line and answers each with one line of JSON.
imports.gi.versions.Atspi = '2.0';
const {Atspi, Gio, GioUnix, GLib} = imports.gi;

const MUTTER = 'org.gnome.Mutter.RemoteDesktop';
const PROGRAM = 'unifi-remote-agent-question';
const call = (path, iface, method, args = null) => Gio.DBus.session.call_sync(MUTTER, path, iface, method, args, null, 0, 5000, null);
let hands = null;
/// A session of its own. GNOME closes it when the screen locks, so a dead one is replaced.
function device(method, args) {
    for (let tries = 0; ; tries++) {
        try {
            if (!hands) {
                [hands] = call('/org/gnome/Mutter/RemoteDesktop', MUTTER, 'CreateSession').deepUnpack();
                call(hands, `${MUTTER}.Session`, 'Start');
            }
            return call(hands, `${MUTTER}.Session`, method, args);
        } catch (error) {
            hands = null;
            if (tries)
                throw error;
        }
    }
}
const wait = ms => GLib.usleep(ms * 1000);
const move = (x, y) => device('NotifyPointerMotionRelative', new GLib.Variant('(dd)', [x, y]));
const button = down => device('NotifyPointerButton', new GLib.Variant('(ib)', [0x110, down]));
const key = (code, down) => device('NotifyKeyboardKeycode', new GLib.Variant('(ub)', [code, down]));
const run = command => {
    const [, out] = GLib.spawn_command_line_sync(command);
    return new TextDecoder().decode(out).trim();
};

function* everything(node) {
    yield node;
    for (let i = 0; i < node.get_child_count(); i++) {
        const child = node.get_child_at_index(i);
        if (child)
            yield* everything(child);
    }
}
function* ours() {
    const desktop = Atspi.get_desktop(0);
    for (let i = 0; i < desktop.get_child_count(); i++) {
        const program = desktop.get_child_at_index(i);
        try {
            if (!run(`cat /proc/${program.get_process_id()}/comm`).startsWith(PROGRAM.slice(0, 15)))
                continue;
        } catch {
            continue;
        }
        for (let j = 0; j < program.get_child_count(); j++) {
            const window = program.get_child_at_index(j);
            if (window)
                yield window;
        }
    }
}
const shown = node => node.get_state_set().contains(Atspi.StateType.SHOWING);
function find(name) {
    for (const window of ours()) {
        for (const node of everything(window)) {
            if (node.get_name() === name && node.get_role_name().includes('button') && shown(node))
                return [window, node];
        }
    }
    throw new Error(`no button ${name}`);
}
/// Where the middle of a button is on the screen.
function place(name) {
    const [window, node] = find(name);
    const id = run(`xdotool search --pid ${window.get_process_id()} --onlyvisible --name .`).split('\n').at(-1);
    const at = Object.fromEntries(run(`xdotool getwindowgeometry --shell ${id}`).split('\n').map(line => line.split('=')));
    const inside = one => one.get_component_iface().get_extents(Atspi.CoordType.WINDOW);
    const own = inside(node);
    // The X window has the shadow around it, which the place inside does not count.
    const shadow = (Number(at.WIDTH) - inside(window).width) / 2;
    return [Number(at.X) + shadow + own.x + own.width / 2, Number(at.Y) + shadow + own.y + own.height / 2];
}
function click(x, y) {
    // The first move of a new session only announces its mouse.
    move(1, 1);
    wait(50);
    // To the bottom left corner, and from there in steps. The top left one is GNOME's hot corner, which
    // opens the overview.
    move(-20000, 0);
    move(0, 20000);
    wait(50);
    const bottom = Number(run('xdotool getdisplaygeometry').split(' ')[1]) - 1;
    for (let i = 0; i < 20; i++) {
        move(x / 20, (y - bottom) / 20);
        wait(10);
    }
    wait(100);
    button(true);
    button(false);
}

const read = window => ({
    role: window.get_role_name(),
    focus: window.get_state_set().contains(Atspi.StateType.ACTIVE),
    text: [...everything(window)].filter(node => shown(node) && node.get_name())
        .map(node => `${node.get_role_name()}: ${node.get_name()}`),
});
const commands = {
    // A window may go away while it is read.
    windows: () => [...ours()].flatMap(window => {
        try {
            return [read(window)];
        } catch {
            return [];
        }
    }),
    press: name => find(name)[1].get_action_iface().do_action(0),
    click: name => {
        const at = place(name);
        click(...at);
        return at;
    },
    /// A place on the screen, in pixels.
    point: at => click(...at.split(' ').map(Number)),
    /// Key codes that go down one after another, then up again.
    keys: codes => {
        const all = codes.split(' ').map(Number);
        for (const code of all)
            key(code, true);
        for (const code of all.reverse())
            key(code, false);
    },
    move: by => move(...by.split(' ').map(Number)),
};

Atspi.init();
const input = new Gio.DataInputStream({base_stream: new GioUnix.InputStream({fd: 0})});
const loop = new GLib.MainLoop(null, false);
function next() {
    input.read_line_async(0, null, (_, result) => {
        const [line] = input.read_line_finish_utf8(result);
        if (line === null) {
            loop.quit();
            return;
        }
        const [command, ...rest] = line.split(' ');
        let answer;
        try {
            answer = {done: commands[command](rest.join(' ')) ?? true};
        } catch (error) {
            answer = {error: error.message};
        }
        print(JSON.stringify(answer));
        next();
    });
}
next();
loop.run();
