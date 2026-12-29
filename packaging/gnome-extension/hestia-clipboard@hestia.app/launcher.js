// The Hestia launcher, drawn by the shell: a Spotlight-style bar that opens on Alt+Space.
// The searching is done by `hestia --serve`, kept running in the background; this file only draws
// the bar, sends what you type and shows what comes back. No plugins.
import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import St from 'gi://St';
import Shell from 'gi://Shell';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

// Shell 51 deprecates Gio.DesktopAppInfo for GioUnix.DesktopAppInfo; fall back where it is missing
let DesktopAppInfo = Gio.DesktopAppInfo;
try {
    DesktopAppInfo = (await import('gi://GioUnix?version=2.0')).default.DesktopAppInfo ?? DesktopAppInfo;
} catch (_e) { /* older Shell */ }

const WIDTH = 680;
const ANSWER_MS = 1500; // an engine that has not answered by then is hung: restart it
const ROW = 44;

function palette() {
    let light = false;
    try {
        light = new Gio.Settings({schema_id: 'org.gnome.desktop.interface'}).get_string('color-scheme') === 'prefer-light';
    } catch (_e) { /* dark */ }
    return light
        ? {card: 'rgba(250,250,252,0.97)', line: 'rgba(0,0,0,0.08)', shadow: '0 10px 30px rgba(0,0,0,0.14)', text: '#1d1d1f', dim: 'rgba(0,0,0,0.5)'}
        : {card: 'rgba(32,32,35,0.97)', line: 'rgba(255,255,255,0.08)', shadow: '0 10px 30px rgba(0,0,0,0.30)', text: '#f2f2f4', dim: 'rgba(255,255,255,0.55)'};
}

export class Launcher {
    constructor() {
        this._actor = null;
        this._proc = null;
        this._hits = [];
        this._sel = 0;
        this._grab = null;
        this._closing = false;
        this._rows = [];
        this._timer = 0;
        this._waiting = false; // a query is out and its answer has not come back
        this._enterQueued = false; // Enter was pressed during that wait
    }

    // ---- the engine
    _ensureEngine() {
        if (this._proc) return;
        // installed to ~/.local/bin by install.sh; ~/.cargo/bin when built with cargo install; else whatever PATH finds
        const exe = ['.local/bin', '.cargo/bin'].map(d => GLib.build_filenamev([GLib.get_home_dir(), d, 'hestia']))
            .find(p => GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE)) ?? 'hestia';
        try {
            this._proc = Gio.Subprocess.new([exe, '--serve'], Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
        } catch (e) {
            console.error(`hestia launcher: cannot start the engine: ${e}`);
            this._proc = null;
            return;
        }
        const proc = this._proc;
        this._in = proc.get_stdin_pipe();
        this._out = new Gio.DataInputStream({base_stream: proc.get_stdout_pipe()});
        const next = () => {
            this._out.read_line_async(GLib.PRIORITY_DEFAULT, null, (stream, res) => {
                let line = null;
                try { [line] = stream.read_line_finish_utf8(res); } catch (_e) { line = null; }
                if (line === null) {
                    if (this._proc === proc) this._proc = null; // it ended: start again next time
                    return;
                }
                this._reply(line);
                next();
            });
        };
        next();
    }

    _send(obj) {
        this._ensureEngine();
        if (!this._proc) return;
        try {
            this._in.write_all(new TextEncoder().encode(JSON.stringify(obj) + '\n'), null);
            this._in.flush(null);
        } catch (e) {
            console.error(`hestia launcher: engine write failed: ${e}`);
            this._proc = null;
        }
    }

    _reply(line) {
        let v;
        try { v = JSON.parse(line); } catch (_e) { return; }
        if (v.copy !== undefined) {
            St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, v.copy);
        } else if (v.hits && this._actor) {
            this._hits = v.hits;
            this._sel = 0;
            this._waiting = false;
            this._unwatch();
            this._render();
            // Enter pressed before this answer arrived opens the top result, never nothing
            if (this._enterQueued) { this._enterQueued = false; this._run(0); }
        } else if (v.done === false) {
            // the engine could not open it: say so where the person is looking
            Main.notify('Hestia', v.error || "Couldn't open that.");
        }
    }

    // ---- the bar
    toggle() {
        if (this._actor && !this._closing) this.close(); else this.open();
    }

    open() {
        if (this._actor && this._closing) this._destroy(); // reopened while it was leaving
        if (this._actor) return;
        const c = palette();
        const monitor = Main.layoutManager.currentMonitor ?? Main.layoutManager.primaryMonitor;
        this._actor = new St.Widget({
            reactive: true, x: monitor.x, y: monitor.y, width: monitor.width, height: monitor.height,
            opacity: 0,
        });
        this._actor.connect('button-press-event', () => { this.close(); return Clutter.EVENT_STOP; });

        this._card = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL, reactive: true,
            width: WIDTH,
            // placed outright (not by margins): centred across, 14% of the screen height down from the top
            x: Math.round((monitor.width - WIDTH) / 2), y: Math.round(monitor.height * 0.14),
            style: `background-color: ${c.card}; border-radius: 24px; border: 1px solid ${c.line}; box-shadow: ${c.shadow}; padding: 0;`,
        });
        this._card.connect('button-press-event', () => Clutter.EVENT_STOP);
        // the height animation clips this inner box, never the card: clipping the card cuts its shadow
        // off at the rectangle, which shows as dark square corners around the rounded bar
        this._body = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, x_expand: true, clip_to_allocation: true});
        this._card.add_child(this._body);

        const bar = new St.BoxLayout({style: 'padding: 0 22px; height: 64px;', y_align: Clutter.ActorAlign.CENTER});
        const glass = new St.Icon({icon_name: 'system-search-symbolic', icon_size: 24, style: `color: ${c.dim};`, y_align: Clutter.ActorAlign.CENTER});
        this._entry = new St.Entry({
            hint_text: 'Hestia Search', x_expand: true, can_focus: true, y_align: Clutter.ActorAlign.CENTER,
            style: `background: transparent; background-color: transparent; border: none; box-shadow: none; color: ${c.text}; font-size: 22px; caret-color: ${c.text}; margin-left: 14px; padding: 0;`,
        });
        bar.add_child(glass);
        bar.add_child(this._entry);
        this._body.add_child(bar);

        this._list = new St.BoxLayout({orientation: Clutter.Orientation.VERTICAL, style: 'padding: 4px 8px 10px 8px;', visible: false});
        this._rule = new St.Widget({style: `height: 1px; background-color: ${c.line};`, visible: false});
        this._body.add_child(this._rule);
        this._body.add_child(this._list);
        this._actor.add_child(this._card);
        this._c = c;

        const text = this._entry.clutter_text;
        // the Shell theme paints StEntry:focus with an !important ring and tint that inline style cannot beat:
        // keep the entry from ever carrying the focus pseudo-class
        const noRing = () => this._entry.remove_style_pseudo_class('focus');
        text.connect_after('key-focus-in', noRing);
        this._entry.connect('style-changed', noRing);
        text.connect('text-changed', () => this._typed());
        text.connect('key-press-event', (_a, ev) => this._key(ev));
        // GNOME 51's ClutterText takes Enter itself and only says 'activate': no key-press-event arrives.
        // Older Shells send the key first and _key stops it there, so this never runs twice.
        text.connect('activate', () => { if (!this._closing) this._run(this._sel); });

        Main.uiGroup.add_child(this._actor);
        this._grab = Main.pushModal(this._actor, {actionMode: Shell.ActionMode.POPUP});
        if (!this._grab) { this._destroy(); return; }
        this._entry.grab_key_focus();
        // it lifts into place: fades in, grows from 94%, settles down from 10px above
        this._actor.opacity = 255;
        this._card.set_pivot_point(0.5, 0.0);
        this._card.set({opacity: 0, scale_x: 0.94, scale_y: 0.94, translation_y: -10});
        this._card.ease({
            opacity: 255, scale_x: 1, scale_y: 1, translation_y: 0,
            duration: 200, mode: Clutter.AnimationMode.EASE_OUT_EXPO,
        });
        this._ensureEngine();
    }

    close() {
        if (!this._actor || this._closing) return;
        this._unwatch();
        this._waiting = false;
        if (this._grab) { Main.popModal(this._grab); this._grab = null; }
        // focus goes back at once; the card quietly shrinks away
        this._closing = true;
        const actor = this._actor;
        this._card.ease({
            opacity: 0, scale_x: 0.97, scale_y: 0.97, translation_y: -4,
            duration: 110, mode: Clutter.AnimationMode.EASE_IN_QUAD,
            onComplete: () => { if (this._actor === actor) this._destroy(); },
        });
    }

    _destroy() {
        this._actor?.destroy();
        this._actor = null;
        this._closing = false;
        this._hits = [];
        this._rows = [];
    }

    destroy() {
        this._unwatch();
        this.close();
        try { this._proc?.force_exit(); } catch (_e) { /* already gone */ }
        this._proc = null;
    }

    _typed() {
        const q = this._entry.get_text();
        this._enterQueued = false;
        if (!q.trim()) {
            this._hits = [];
            this._waiting = false;
            this._unwatch();
            this._render();
            return;
        }
        this._waiting = true;
        this._send({q});
        this._watch(q);
    }

    // A hung engine must never wedge the bar: no answer in time -> kill it, start a fresh one, ask again.
    _watch(q) {
        this._unwatch();
        this._timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ANSWER_MS, () => {
            this._timer = 0;
            if (!this._waiting || !this._actor) return GLib.SOURCE_REMOVE;
            try { this._proc?.force_exit(); } catch (_e) { /* already gone */ }
            this._proc = null;
            this._send({q});
            this._watch(q);
            return GLib.SOURCE_REMOVE;
        });
    }

    _unwatch() {
        if (this._timer) GLib.source_remove(this._timer);
        this._timer = 0;
    }

    _key(ev) {
        const k = ev.get_key_symbol();
        if (k === Clutter.KEY_Escape) { this.close(); return Clutter.EVENT_STOP; }
        if (k === Clutter.KEY_Down || (k === Clutter.KEY_Tab)) { this._move(1); return Clutter.EVENT_STOP; }
        if (k === Clutter.KEY_Up || k === Clutter.KEY_ISO_Left_Tab) { this._move(-1); return Clutter.EVENT_STOP; }
        if (k === Clutter.KEY_Return || k === Clutter.KEY_KP_Enter || k === Clutter.KEY_ISO_Enter) { this._run(this._sel); return Clutter.EVENT_STOP; }
        return Clutter.EVENT_PROPAGATE;
    }

    _move(d) {
        if (!this._hits.length) return;
        this._sel = (this._sel + d + this._hits.length) % this._hits.length;
        this._paint();
    }

    _select(i) {
        if (this._sel === i) return;
        this._sel = i;
        this._paint();
    }

    _paint() {
        const c = this._c;
        this._rows.forEach((r, i) => {
            const on = i === this._sel;
            r.row.style = `height: ${ROW}px; padding: 0 12px; border-radius: 10px; spacing: 14px;` + (on ? ' background-color: -st-accent-color;' : '');
            r.title.style = `font-size: 15px; color: ${on ? '-st-accent-fg-color' : c.text};`;
            r.sub.style = `font-size: 12px; color: ${on ? '-st-accent-fg-color' : c.dim};`;
        });
    }

    _run(i) {
        // an answer is still on its way: wait for it rather than act on a stale list
        if (this._waiting) { this._enterQueued = true; return; }
        if (!this._hits[i]) return;
        this._send({run: i});
        this.close();
    }

    _icon(h) {
        const size = 28;
        if (h.kind === 'app') {
            try {
                const info = DesktopAppInfo.new_from_filename(h.path);
                const gicon = info?.get_icon();
                if (gicon) return new St.Icon({gicon, icon_size: size});
            } catch (_e) { /* fall through */ }
        }
        const name = {clip: 'edit-paste-symbolic', file: 'text-x-generic-symbolic', screen: 'user-home-symbolic'}[h.kind];
        // one 28px slot for every row: an app without an icon gets a neutral rounded square, so labels stay aligned
        const slot = new St.Bin({style: `width: ${size}px; height: ${size}px; border-radius: 7px; background-color: ${this._c.line};`, y_align: Clutter.ActorAlign.CENTER});
        slot.set_child(new St.Icon({icon_name: name ?? 'application-x-executable-symbolic', icon_size: 16, style: `color: ${this._c.dim};`}));
        return slot;
    }

    _render() {
        if (!this._actor) return;
        const c = this._c;
        const before = this._body.height;
        this._list.destroy_all_children();
        this._rows = [];
        const any = this._hits.length > 0;
        this._list.visible = any;
        this._rule.visible = any;
        let last = null;
        let n = 0;
        this._hits.forEach((h, i) => {
            const heading = h.top ? 'Top Hit' : h.group;
            if (heading !== last) {
                const label = new St.Label({text: heading, style: `color: ${c.dim}; font-size: 12px; font-weight: bold; padding: 10px 12px 4px 12px;`});
                this._list.add_child(label);
                this._appear(label, n++);
                last = heading;
            }
            const row = new St.BoxLayout({reactive: true, track_hover: true, y_align: Clutter.ActorAlign.CENTER});
            const title = new St.Label({text: h.title, x_expand: true, y_align: Clutter.ActorAlign.CENTER});
            const sub = new St.Label({text: h.sub ?? '', y_align: Clutter.ActorAlign.CENTER});
            row.add_child(this._icon(h));
            row.add_child(title);
            row.add_child(sub);
            row.connect('button-press-event', () => { this._run(i); return Clutter.EVENT_STOP; });
            row.connect('enter-event', () => { this._select(i); return Clutter.EVENT_PROPAGATE; });
            this._list.add_child(row);
            this._rows.push({row, title, sub});
            this._appear(row, n++);
        });
        this._paint();
        this._grow(before);
    }

    // rows slide up and fade in one after another, like Spotlight's results
    _appear(actor, n) {
        if (n > 9) return;
        actor.set({opacity: 0, translation_y: 6});
        actor.ease({
            opacity: 255, translation_y: 0, delay: Math.min(n, 8) * 16, duration: 170,
            mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
        });
    }

    // the card eases to its new height instead of jumping
    _grow(before) {
        const body = this._body;
        body.remove_all_transitions();
        body.set_height(-1);
        const [, natural] = body.get_preferred_height(WIDTH - 2); // inside the 1px border
        if (!before || Math.abs(natural - before) < 2) return;
        body.set_height(before);
        body.ease({
            height: natural, duration: 180, mode: Clutter.AnimationMode.EASE_OUT_CUBIC,
            onComplete: () => body.set_height(-1),
        });
    }
}
