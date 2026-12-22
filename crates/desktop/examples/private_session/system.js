// As much of GDM and logind as GNOME Shell needs before it will lock its screen, for the private
// system bus of run.sh.
const {Gio, GLib} = imports.gi;

const bus = Gio.DBus.system;
const SESSION = '/org/freedesktop/login1/session/auto';

function serve(path, xml, object) {
    const exported = Gio.DBusExportedObject.wrapJSObject(xml, object);
    exported.export(bus, path);
    return exported;
}

// Only what is referred to stays exported.
const served = [];

served.push(serve('/org/gnome/DisplayManager/Manager', `<node><interface name="org.gnome.DisplayManager.Manager">
    <property name="Version" type="s" access="read"/></interface></node>`, {Version: '51.0'}));

const session = serve(SESSION, `<node><interface name="org.freedesktop.login1.Session">
    <method name="SetLockedHint"><arg type="b" direction="in"/></method>
    <signal name="Lock"/><signal name="Unlock"/>
    <property name="Id" type="s" access="read"/><property name="Active" type="b" access="read"/>
    <property name="State" type="s" access="read"/><property name="Class" type="s" access="read"/>
    <property name="LockedHint" type="b" access="read"/></interface></node>`, {
    Id: 'auto', Active: true, State: 'active', Class: 'user', LockedHint: false,
    SetLockedHint(hint) {
        this.LockedHint = hint;
    },
});

served.push(serve('/org/freedesktop/login1', `<node><interface name="org.freedesktop.login1.Manager">
    <method name="GetSession"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
    <method name="LockSession"><arg type="s" direction="in"/></method>
    <method name="UnlockSession"><arg type="s" direction="in"/></method></interface></node>`, {
    GetSession: () => SESSION,
    LockSession: () => session.emit_signal('Lock', null),
    UnlockSession: () => session.emit_signal('Unlock', null),
}));

let missing = 2;
for (const name of ['org.gnome.DisplayManager', 'org.freedesktop.login1']) {
    Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, () => {
        if (--missing === 0)
            print('ready');
    }, null);
}
new GLib.MainLoop(null, false).run();
