// Uses a program as a screen reader does: finds what it shows in the accessibility tree and sets it
// off there. Reads one JSON command a line and answers each with one line.
imports.gi.versions.Atspi = '2.0';
const {Atspi, Gio, GioUnix, GLib} = imports.gi;

Atspi.init();
const APP = 'unifi-remote-window';
const quiet = (get, otherwise) => {
    try {
        return get() ?? otherwise;
    } catch {
        return otherwise;
    }
};

function application() {
    const desktop = Atspi.get_desktop(0);
    for (let i = 0; i < desktop.get_child_count(); i++) {
        const app = quiet(() => desktop.get_child_at_index(i), null);
        if (app && quiet(() => app.get_name(), '') === APP)
            return app;
    }
    return null;
}

function* all(node, depth = 0) {
    if (!node || depth > 60)
        return;
    node.clear_cache_single();
    yield [node, depth];
    const count = quiet(() => node.get_child_count(), 0);
    for (let i = 0; i < count; i++)
        yield* all(quiet(() => node.get_child_at_index(i), null), depth + 1);
}

const states = ['showing', 'sensitive', 'focused', 'checked', 'selected', 'editable'];
function about(node, depth) {
    const set = quiet(() => node.get_state_set(), null);
    const has = {};
    for (const state of states)
        has[state] = set?.contains(Atspi.StateType[state.toUpperCase()]) ?? false;
    const text = has.editable ? quiet(() => Atspi.Text.get_text(node, 0, -1), '') : undefined;
    const box = quiet(() => node.get_extents(Atspi.CoordType.WINDOW), null);
    return {
        // Before GNOME 47 a button was a "push button".
        role: quiet(() => node.get_role_name(), '').replace('push button', 'button'), name: quiet(() => node.get_name(), ''),
        description: quiet(() => node.get_description(), ''), text, depth, ...has,
        box: box && [box.x, box.y, box.width, box.height],
    };
}

function find({role, name, within, nth = 0}) {
    let inside = 0;
    for (const [node, depth] of all(application())) {
        const it = about(node, depth);
        if (within) {
            if (inside && depth <= inside)
                inside = 0;
            if (!inside && it.name === within && it.showing && !['button', 'label'].includes(it.role))
                inside = depth;
            if (!inside)
                continue;
        }
        if (it.showing && (!role || it.role === role) && (name === undefined || it.name === name) && nth-- === 0)
            return node;
    }
    throw new Error(`there is no ${role ?? ''} "${name}"${within ? ` in "${within}"` : ''}`);
}

const commands = {
    there: () => application() !== null,
    tree: () => [...all(application())].map(([node, depth]) => about(node, depth)).filter(it => it.showing),
    press: what => find(what).do_action(0),
};

const input = new Gio.DataInputStream({base_stream: new GioUnix.InputStream({fd: 0})});
const loop = new GLib.MainLoop(null, false);
const next = () => input.read_line_async(0, null, (_, result) => {
    const [line] = input.read_line_finish_utf8(result);
    if (line === null)
        return loop.quit();
    const {command, ...what} = JSON.parse(line);
    try {
        print(JSON.stringify({ok: true, value: commands[command](what)}));
    } catch (error) {
        print(JSON.stringify({ok: false, error: error.message}));
    }
    return next();
});
next();
loop.run();
