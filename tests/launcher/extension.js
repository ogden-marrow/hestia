// Test only (tests/launcher.sh): opens the launcher inside a throwaway headless Shell and drives it
// with a virtual keyboard and mouse, so what is checked is what a person's keys and clicks do.
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const wait = ms => new Promise(r => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { r(); return false; }));
const log = s => console.log('HT ' + s);

export default class LauncherTest extends Extension {
    enable() {
        const done = GLib.getenv('HT_DONE');
        this._run()
            .then(() => GLib.file_set_contents(done, 'done'))
            .catch(e => { log(`ERR ${e} ${e.stack}`); GLib.file_set_contents(done, 'err'); });
    }

    disable() {}

    async _run() {
        const {Launcher} = await import('file://' + GLib.getenv('HT_LAUNCHER'));
        await wait(3000);
        Main.overview.hide();
        await wait(1000);
        const seat = global.stage.context.get_backend().get_default_seat();
        const kbd = seat.create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
        const mouse = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
        const now = () => GLib.get_monotonic_time();
        const tap = async (k, pause = 120) => {
            kbd.notify_keyval(now(), k, Clutter.KeyState.PRESSED);
            await wait(20);
            kbd.notify_keyval(now(), k, Clutter.KeyState.RELEASED);
            await wait(pause);
        };
        const click = async (x, y) => {
            mouse.notify_absolute_motion(now(), x, y);
            await wait(150);
            mouse.notify_button(now(), Clutter.BUTTON_PRIMARY, Clutter.ButtonState.PRESSED);
            await wait(30);
            mouse.notify_button(now(), Clutter.BUTTON_PRIMARY, Clutter.ButtonState.RELEASED);
            await wait(150);
        };
        const launched = () => {
            try {
                return new TextDecoder().decode(GLib.file_get_contents(GLib.getenv('HT_LOG'))[1]).trim().split('\n').join(',');
            } catch (_e) {
                return '';
            }
        };
        const clear = () => GLib.file_set_contents(GLib.getenv('HT_LOG'), '');
        const check = (name, ok, detail = '') => log(`check ${ok ? 'ok  ' : 'FAIL'} ${name}${ok ? '' : ' ' + detail}`);

        const l = new Launcher();
        const open = async (text = 'zzqtest', settle = 800) => {
            l.close();
            await wait(400);
            clear();
            l.open();
            await wait(500);
            for (const ch of text) await tap(ch.charCodeAt(0), 40);
            await wait(settle);
        };
        const isOpen = () => !!l._actor && !l._closing;

        await open();
        await tap(Clutter.KEY_Return, 1500);
        check('Enter opens the top app and closes the bar', launched() === 'one' && !isOpen(), `launched=${launched()} open=${isOpen()}`);

        await open();
        await tap(Clutter.KEY_Down);
        check('Down moves exactly one row', l._sel === 1, `selected=${l._sel}`);
        await tap(Clutter.KEY_Return, 1500);
        check('Enter opens the row moved to', launched() === 'two', `launched=${launched()}`);

        await open();
        await tap(Clutter.KEY_Down);
        await tap(Clutter.KEY_Up);
        check('Up moves back one row', l._sel === 0, `selected=${l._sel}`);
        await tap(Clutter.KEY_Tab);
        check('Tab moves exactly one row', l._sel === 1, `selected=${l._sel}`);

        await open();
        await tap(Clutter.KEY_KP_Enter, 1500);
        check('keypad Enter opens the top app, once', launched() === 'one', `launched=${launched()}`);

        await open();
        await tap(Clutter.KEY_Escape, 500);
        check('Escape closes the bar', !isOpen());

        await open('zzqtest', 0);
        await tap(Clutter.KEY_Return, 2000);
        check('Enter pressed at once still opens the top app', launched() === 'one', `launched=${launched()}`);

        await open();
        const [x, y] = l._rows[1].row.get_transformed_position();
        const [w, h] = l._rows[1].row.get_transformed_size();
        await click(x + w / 2, y + h / 2);
        await wait(1500);
        check('clicking a row opens it', launched() === 'two', `launched=${launched()}`);

        await open();
        await click(20, 600);
        await wait(400);
        check('clicking outside closes the bar', !isOpen());
    }
}
