// Extension GNOME Shell de Ferrovisor : presse-papiers texte, rien d'autre.
//
// Elle exporte sur le bus de session `io.github.ferrovisor.Clipboard` :
//   - méthode Subscribe()     : l'assistant de session demande à recevoir les changements ;
//   - méthode SetText(s text) : remplace le presse-papiers ;
//   - signal  Changed(s text) : le presse-papiers (CLIPBOARD) a changé, avec son texte UTF-8.
//
// Exposition réduite au minimum : le bus de session est ouvert à tous les processus de
// l'utilisateur, donc l'extension ne fait confiance à personne par défaut.
//   - Subscribe n'est accepté que d'un processus dont le programme est l'agent installé
//     (/usr/local/sbin/fv-agent, appartenant à root, lié statiquement) ; l'identité vient du
//     démon du bus (GetConnectionUnixProcessID), pas de l'appelant ;
//   - le signal Changed n'est JAMAIS diffusé : il est envoyé en direct au seul abonné
//     (aucune règle de correspondance d'un autre client ne le voit, pas d'écoute passive) ;
//   - SetText n'est accepté que de l'abonné ;
//   - une application en bac à sable (Flatpak) n'atteint pas ce nom : son proxy D-Bus ne laisse
//     passer que les noms autorisés.
// Aucun contenu du presse-papiers n'est journalisé ; les textes de plus de MAX_BYTES octets
// UTF-8 ne sont pas transmis.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import Meta from 'gi://Meta';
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
    <property name="Version" type="u" access="read"/>
  </interface>
</node>`;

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
        this._subscriber = null;
        this._clipboard = null;
        this._selection = null;
    }

    get Version() {
        return 3;
    }

    SubscribeAsync(_params, invocation) {
        const sender = invocation.get_sender();
        if (!sender || !this._isAgent(sender)) {
            this._deny(invocation);
            return;
        }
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
}
