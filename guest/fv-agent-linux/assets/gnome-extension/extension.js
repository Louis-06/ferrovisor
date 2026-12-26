// Extension GNOME Shell de Ferrovisor : presse-papiers texte et mode Cohérence, rien d'autre.
//
// Elle exporte sur le bus de session `io.github.ferrovisor.Clipboard` :
//   - méthode Subscribe()     : l'assistant de session demande à recevoir les changements ;
//   - méthode SetText(s text) : remplace le presse-papiers ;
//   - signal  Changed(s text) : le presse-papiers (CLIPBOARD) a changé, avec son texte UTF-8.
// Mode Cohérence (les fenêtres de la VM apparaissent parmi celles du Mac) :
//   - Coherence(b, i, i, i, i) : masque la barre et le dock, et règle la zone de travail ; `false` remet tout ;
//   - signal Windows(s json)   : liste des fenêtres, à chaque changement ;
//   - WindowAction(t id, s)    : activate, close, minimize ou restore ;
//   - ShowApps(), Icon(s app)  : grille des applications ; icône PNG en base64.
//
// Exposition réduite au minimum : le bus de session est ouvert à tous les processus de
// l'utilisateur, donc l'extension ne fait confiance à personne par défaut.
//   - Subscribe n'est accepté que d'un processus dont le programme est l'agent installé
//     (/usr/local/sbin/fv-agent, appartenant à root, lié statiquement) ; l'identité vient du
//     démon du bus (GetConnectionUnixProcessID), pas de l'appelant ;
//   - les signaux Changed et Windows ne sont JAMAIS diffusés : ils sont envoyés en direct au seul abonné
//     (aucune règle de correspondance d'un autre client ne le voit, pas d'écoute passive) ;
//   - les autres méthodes ne sont acceptées que de l'abonné ;
//   - une application en bac à sable (Flatpak) n'atteint pas ce nom : son proxy D-Bus ne laisse
//     passer que les noms autorisés.
// Aucun contenu du presse-papiers n'est journalisé ; les textes de plus de MAX_BYTES octets
// UTF-8 ne sont pas transmis.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const BUS_NAME = 'io.github.ferrovisor.Clipboard';
const OBJECT_PATH = '/io/github/ferrovisor/Clipboard';
const IFACE_NAME = 'io.github.ferrovisor.Clipboard';
const AGENT_EXE = '/usr/local/sbin/fv-agent';
const MAX_BYTES = 4 * 1024 * 1024;
const IFACE = `<node>
  <interface name="${IFACE_NAME}">
    <method name="Subscribe"/>
    <method name="SetText"><arg type="s" direction="in" name="text"/></method>
    <method name="SetFiles"><arg type="as" direction="in" name="uris"/></method>
    <signal name="Changed"><arg type="s" name="text"/></signal>
    <method name="Coherence">
      <arg type="b" direction="in" name="on"/>
      <arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/>
      <arg type="i" direction="in" name="width"/><arg type="i" direction="in" name="height"/>
    </method>
    <method name="WindowAction">
      <arg type="t" direction="in" name="id"/><arg type="s" direction="in" name="action"/>
    </method>
    <method name="ShowApps"/>
    <method name="Icon">
      <arg type="s" direction="in" name="app"/><arg type="s" direction="out" name="png"/>
    </method>
    <signal name="Windows"><arg type="s" name="json"/></signal>
    <property name="Version" type="u" access="read"/>
  </interface>
</node>`;

// Éléments de GNOME Shell montrés comme des fenêtres (ce ne sont pas des fenêtres Mutter).
const ID_OVERVIEW = 0x1F0000001;
const ID_BANNER = 0x1F0000002;
const ID_DIALOG = 0x1F0000100;
const MAX_WINDOWS = 200;

const utf8Length = text => new TextEncoder().encode(text).length;

export default class FerrovisorClipboard extends Extension {
    // Programme du processus qui possède la connexion `sender` : l'agent installé ?
    _isAgent(sender) {
        try {
            const reply = Gio.DBus.session.call_sync(
                'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                'GetConnectionUnixProcessID', new GLib.Variant('(s)', [sender]),
                null, Gio.DBusCallFlags.NONE, 1000, null);
            const pid = reply.deepUnpack()[0];
            let exe = GLib.file_read_link(`/proc/${pid}/exe`);
            // Agent remplacé par une mise à jour depuis son lancement.
            if (exe.endsWith(' (deleted)'))
                exe = exe.slice(0, -' (deleted)'.length);
            return exe === AGENT_EXE;
        } catch (_e) {
            return false;
        }
    }

    _deny(invocation) {
        invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
            'réservé à l\'assistant de session Ferrovisor');
    }

    enable() {
        this._subscriber = null;
        this._clipboard = St.Clipboard.get_default();
        this._selection = global.display.get_selection();
        this._exported = Gio.DBusExportedObject.wrapJSObject(IFACE, this);
        this._exported.export(Gio.DBus.session, OBJECT_PATH);
        this._owner = Gio.bus_own_name_on_connection(
            Gio.DBus.session, BUS_NAME, Gio.BusNameOwnerFlags.NONE, null, null);
        this._handler = this._selection.connect('owner-changed', (_sel, type) => {
            if (type !== Meta.SelectionType.SELECTION_CLIPBOARD || this._subscriber === null)
                return;
            this._clipboard.get_text(St.ClipboardType.CLIPBOARD, (_c, text) => {
                if (this._subscriber === null || text === null || text === undefined || text === '')
                    return;
                if (utf8Length(text) > MAX_BYTES)
                    return;
                // Envoi direct à l'abonné : pas de diffusion.
                Gio.DBus.session.emit_signal(this._subscriber, OBJECT_PATH, IFACE_NAME,
                    'Changed', new GLib.Variant('(s)', [text]));
            });
        });
    }

    disable() {
        if (this._handler) {
            this._selection.disconnect(this._handler);
            this._handler = null;
        }
        if (this._owner) {
            Gio.bus_unown_name(this._owner);
            this._owner = 0;
        }
        if (this._exported) {
            this._exported.unexport();
            this._exported = null;
        }
        this._coherenceOff();
        this._subscriber = null;
        this._clipboard = null;
        this._selection = null;
    }

    get Version() {
        return 4;
    }

    SubscribeAsync(_params, invocation) {
        const sender = invocation.get_sender();
        if (!sender || !this._isAgent(sender)) {
            this._deny(invocation);
            return;
        }
        // Un nouvel assistant repart d'un bureau normal.
        if (sender !== this._subscriber)
            this._coherenceOff();
        this._subscriber = sender;
        invocation.return_value(null);
    }

    SetTextAsync(params, invocation) {
        const sender = invocation.get_sender();
        if (!sender || sender !== this._subscriber) {
            this._deny(invocation);
            return;
        }
        const [text] = params;
        if (utf8Length(text) <= MAX_BYTES)
            this._clipboard.set_text(St.ClipboardType.CLIPBOARD, text);
        invocation.return_value(null);
    }

    // Fichiers copiés (URI file://) : même contenu qu'une copie dans Fichiers (Nautilus), lu
    // aussi par les autres gestionnaires. Seul l'abonné peut l'appeler ; seules les URI file://
    // sont acceptées, en nombre limité.
    SetFilesAsync(params, invocation) {
        const sender = invocation.get_sender();
        if (!sender || sender !== this._subscriber) {
            this._deny(invocation);
            return;
        }
        const [uris] = params;
        const ok = uris.length > 0 && uris.length <= 1000 && uris.every(u => u.startsWith('file:///'));
        if (!ok) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs',
                'URI file:// attendues');
            return;
        }
        const enc = new TextEncoder();
        this._clipboard.set_content(St.ClipboardType.CLIPBOARD, 'x-special/gnome-copied-files',
            new GLib.Bytes(enc.encode(`copy\n${uris.join('\n')}`)));
        invocation.return_value(null);
    }

    // ----- Mode Cohérence -----

    _fromSubscriber(invocation) {
        const sender = invocation.get_sender();
        if (sender && sender === this._subscriber)
            return true;
        this._deny(invocation);
        return false;
    }

    CoherenceAsync(params, invocation) {
        if (!this._fromSubscriber(invocation))
            return;
        const [on, x, y, width, height] = params;
        try {
            if (on)
                this._coherenceOn({x, y, width, height});
            else
                this._coherenceOff();
            invocation.return_value(null);
        } catch (e) {
            this._coherenceOff();
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', `${e}`);
        }
    }

    // Pixels de l'écran par unité de GNOME Shell (1 si Mutter compte déjà en pixels).
    _ratio() {
        const scale = global.display.get_monitor_scale(Main.layoutManager.primaryIndex);
        return scale / St.ThemeContext.get_for_stage(global.stage).scale_factor;
    }

    _coherenceOn(pixels) {
        const k = this._ratio();
        const area = {};
        for (const [name, v] of Object.entries(pixels))
            area[name] = Math.round(v / k);
        const lm = Main.layoutManager;
        if (!this._co) {
            const co = {bars: [], edges: [], ids: [], last: '', timer: 0};
            this._co = co;
            this._hideBars();
            Main.overview.hide();
            const emit = () => this._emitWindows();
            // Tout changement visible passe par un rendu.
            co.ids.push([global.stage, global.stage.connect('after-paint', emit)]);
            co.ids.push([global.display, global.display.connect('notify::focus-window', emit)]);
            co.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
                this._hideBars();
                emit();
                return GLib.SOURCE_CONTINUE;
            });
        }
        this._co.edges.forEach(e => {
            lm.removeChrome(e);
            e.destroy();
        });
        const m = lm.primaryMonitor;
        const right = m.width - area.x - area.width;
        const bottom = m.height - area.y - area.height;
        const strips = [
            [0, 0, m.width, area.y], [0, m.height - bottom, m.width, bottom],
            [0, 0, area.x, m.height], [m.width - right, 0, right, m.height],
        ];
        this._co.edges = strips.filter(([, , w, h]) => w > 0 && h > 0).map(([x, y, w, h]) => {
            const edge = new St.Widget({x: m.x + x, y: m.y + y, width: w, height: h, reactive: false});
            lm.addChrome(edge, {affectsStruts: true});
            return edge;
        });
        // Notifications sous la barre des menus du Mac.
        this._tray(area.y);
        this._co.last = '';
        lm._queueUpdateRegions();
        this._emitWindows();
    }

    // Barre, dock et panneaux d'extensions : tout ce qui réserve une place au bord de l'écran. Rappelée régulièrement : une
    // extension peut remontrer sa barre, ou la détruire et en créer une autre (dock d'Ubuntu, changement d'échelle).
    _hideBars() {
        const {bars, edges} = this._co;
        const tracked = Main.layoutManager._trackedActors;
        this._co.bars = bars.filter(b => tracked.includes(b.t));
        for (const t of tracked.filter(a => a.affectsStruts && !edges.includes(a.actor))) {
            this._co.bars.push({t, visible: t.actor.visible});
            t.affectsStruts = false;
        }
        this._co.bars.forEach(({t}) => t.actor.visible && t.actor.hide());
    }

    _coherenceOff() {
        const co = this._co;
        if (!co)
            return;
        this._co = null;
        this._tray(0);
        const lm = Main.layoutManager;
        co.ids.forEach(([o, id]) => o.disconnect(id));
        if (co.timer)
            GLib.source_remove(co.timer);
        co.edges.forEach(e => {
            lm.removeChrome(e);
            e.destroy();
        });
        for (const {t, visible} of co.bars) {
            // Une extension désactivée entre-temps a pu détruire la sienne.
            if (!lm._trackedActors.includes(t))
                continue;
            t.affectsStruts = true;
            if (visible)
                t.actor.show();
        }
        lm._queueUpdateRegions();
    }

    _tray(y) {
        const bin = Main.messageTray._bannerBin;
        if (bin)
            bin.translation_y = y;
    }

    _emitWindows() {
        if (!this._co || !this._subscriber || !this._exported)
            return;
        const k = this._ratio();
        const list = this._windowList();
        for (const {rect, grab} of list) {
            for (const o of [rect, grab ?? {}])
                Object.keys(o).forEach(n => (o[n] = Math.round(o[n] * k)));
        }
        const json = JSON.stringify(list);
        if (json === this._co.last)
            return;
        this._co.last = json;
        try {
            Gio.DBus.session.emit_signal(this._subscriber, OBJECT_PATH, IFACE_NAME, 'Windows',
                new GLib.Variant('(s)', [json]));
        } catch (_e) {
        }
    }

    // Même forme que `WindowInfo` (fv-agent-proto), en unités de GNOME Shell ; le dessus d'abord.
    _windowList() {
        const T = Meta.WindowType;
        const workspace = global.workspace_manager.get_active_workspace();
        const tracker = Shell.WindowTracker.get_default();
        const focus = global.display.focus_window;
        const out = this._shellSurfaces();
        const shellOnTop = out.length > 0;
        for (const actor of global.get_window_actors().reverse()) {
            const w = actor.meta_window;
            if (!w || out.length >= MAX_WINDOWS)
                continue;
            const type = w.get_window_type();
            if (type === T.DESKTOP || type === T.DOCK || !w.located_on_workspace(workspace))
                continue;
            let kind = 'popup';
            if (type === T.NORMAL)
                kind = 'normal';
            else if (type === T.DIALOG || type === T.MODAL_DIALOG)
                kind = 'dialog';
            else if ([T.MENU, T.DROPDOWN_MENU, T.POPUP_MENU, T.COMBO].includes(type))
                kind = 'menu';
            else if (type === T.TOOLTIP)
                kind = 'tooltip';
            else if (type === T.OVERRIDE_OTHER)
                kind = 'menu';
            const r = w.get_frame_rect();
            if (r.width < 2 || r.height < 2 || (!actor.visible && !w.minimized))
                continue;
            const info = {
                id: w.get_id(), pid: Math.max(0, w.get_pid()), title: (w.get_title() ?? '').slice(0, 300),
                rect: {x: r.x, y: r.y, width: r.width, height: r.height}, z: out.length, kind,
                owner: w.get_transient_for()?.get_id() ?? 0, topmost: w.is_above(),
                foreground: w === focus && !shellOnTop, minimized: w.minimized,
            };
            if (kind === 'normal' || kind === 'dialog') {
                const app = tracker.get_window_app(w);
                if (app) {
                    info.app_id = app.get_id();
                    info.app_name = app.get_name();
                }
                const full = w.is_maximized?.() ?? w.get_maximized() !== 0;
                if (w.allows_resize() && !full && !w.is_fullscreen())
                    info.grab = {left: 8, top: 8, right: 8, bottom: 8};
            }
            out.push(info);
        }
        return out;
    }

    // Grille des applications, questions du système (mot de passe…) et notifications.
    _shellSurfaces() {
        const out = [];
        const add = (id, title, [x, y], [width, height], kind) => {
            if (width < 2 || height < 2)
                return;
            out.push({
                id, pid: 0, title, rect: {x: Math.round(x), y: Math.round(y), width: Math.round(width), height: Math.round(height)},
                z: out.length, kind, owner: 0, topmost: true, foreground: kind === 'dialog' && !out.some(o => o.foreground),
                minimized: false,
            });
        };
        const group = Main.layoutManager.modalDialogGroup;
        group.get_children().filter(c => c.visible).forEach((c, i) => {
            const box = c.dialogLayout?._dialog ?? c;
            add(ID_DIALOG + i, 'GNOME', box.get_transformed_position(), box.get_transformed_size(), 'dialog');
        });
        const m = Main.layoutManager.primaryMonitor;
        if (Main.overview.visible)
            add(ID_OVERVIEW, 'GNOME', [m.x, m.y], [m.width, m.height], 'dialog');
        const banner = Main.messageTray._banner;
        if (banner?.visible)
            add(ID_BANNER, 'GNOME', banner.get_transformed_position(), banner.get_transformed_size(), 'popup');
        return out;
    }

    WindowActionAsync(params, invocation) {
        if (!this._fromSubscriber(invocation))
            return;
        const [id, action] = params;
        const w = global.get_window_actors().map(a => a.meta_window).find(v => v?.get_id() === Number(id));
        const now = global.get_current_time();
        if (Number(id) === ID_OVERVIEW && action === 'close')
            Main.overview.hide();
        if (w && action === 'activate') {
            Main.activateWindow(w, now);
        } else if (w && action === 'close') {
            w.delete(now);
        } else if (w && action === 'minimize') {
            w.minimize();
        } else if (w && action === 'restore') {
            if (w.minimized)
                w.unminimize();
            else if (w.unmaximize.length > 0)
                w.unmaximize(Meta.MaximizeFlags.BOTH);
            else
                w.unmaximize();
        }
        invocation.return_value(null);
    }

    ShowAppsAsync(_params, invocation) {
        if (!this._fromSubscriber(invocation))
            return;
        Main.overview.showApps();
        invocation.return_value(null);
    }

    IconAsync(params, invocation) {
        if (!this._fromSubscriber(invocation))
            return;
        let png = '';
        try {
            const icon = Shell.AppSystem.get_default().lookup_app(params[0])?.get_icon();
            const info = icon && new St.IconTheme().lookup_by_gicon(icon, 128, St.IconLookupFlags.FORCE_SIZE);
            const [ok, bytes] = info?.load_icon().save_to_bufferv('png', [], []) ?? [false];
            if (ok)
                png = GLib.base64_encode(bytes);
        } catch (_e) {
        }
        invocation.return_value(new GLib.Variant('(s)', [png]));
    }
}
