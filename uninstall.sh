#!/usr/bin/env bash
# Removes what install.sh put on this computer: programs, desktop entry, icons, the GNOME Shell extension,
# the systemd user units and their overrides, and the home-repository setting.
# It does NOT touch your home repository, your settings or your data, unless you pass --purge, which also
# deletes ~/.config/hestia and ~/.local/share/{hestia,lifestream} (including what you taught Hestia and the models Hestia downloaded
# into its own folder, ~/.local/share/hestia/models; downloaded models are otherwise kept, they are large).
set -uo pipefail
purge=0; [ "${1:-}" = "--purge" ] && purge=1
prefix="${PREFIX:-$HOME/.local}"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
unit="$HOME/.config/systemd/user"

systemctl --user disable --now hestia-models.socket 2>/dev/null
systemctl --user stop hestia-models-proxy.service hestia-models.service 2>/dev/null   # Hestia's own model runtime only, never the system Ollama
systemctl --user disable --now hestia-tray.service lifestream-nightly.timer lifestream-morning.timer hestia-watch.timer hestia-rehearse.timer hestia-update.timer 2>/dev/null
systemctl --user stop lifestream-nightly.service lifestream-morning.service hestia-watch.service hestia-rehearse.service hestia-update.service 2>/dev/null
for u in hestia-models.socket hestia-models-proxy.service hestia-models.service hestia-tray.service hestia-watch.service hestia-watch.timer lifestream-nightly.service lifestream-nightly.timer lifestream-morning.service lifestream-morning.timer hestia-rehearse.service hestia-rehearse.timer hestia-update.service hestia-update.timer; do
  rm -rf "${unit:?}/$u" "${unit:?}/$u.d"
done
systemctl --user daemon-reload

pkill -x hestia 2>/dev/null; pkill -x hestia-tray 2>/dev/null
rm -f "$prefix/bin/hestia" "$prefix/bin/hestia-tray" "$prefix/bin/lifestream"
rm -rf "$prefix/libexec/hestia"
# every build folder (the installed one and the one kept for rollback) and what install.sh recorded about them; only
# Hestia's own install folder, never anything the person made
rm -rf "$prefix/lib/hestia"
rm -f "$share/hestia/install.json" "$share/hestia/update.log" "$share/hestia/auto-update.json" "$share/hestia/auto-updates.jsonl"
rm -f "$share/applications/app.hestia.Hestia.desktop" "$share/metainfo/app.hestia.Hestia.metainfo.xml"
rm -f "$share"/icons/hicolor/*/apps/app.hestia.Hestia*.{svg,png}
gtk-update-icon-cache -q -f -t "$share/icons/hicolor" 2>/dev/null
update-desktop-database "$share/applications" 2>/dev/null
rm -rf "$share/gnome-shell/extensions/hestia-clipboard@hestia.app"
# the clipboard history is private: it goes with the program whether or not you purge your settings
rm -f "$share/hestia/clipboard.jsonl"
# the survey's cache is a list of your file names: it goes too (the next `lifestream survey` writes a new one)
rm -f "$share/hestia/survey.json"
rm -f "$HOME/.config/environment.d/hestia.conf"
if command -v gsettings >/dev/null; then
  # drop the extension from the enabled list so GNOME does not look for it
  cur="$(gsettings get org.gnome.shell enabled-extensions 2>/dev/null)"
  new="$(printf '%s' "$cur" | sed -E "s/'hestia-clipboard@hestia.app',? ?//; s/, ?\]/]/")"
  [ "$cur" != "$new" ] && gsettings set org.gnome.shell enabled-extensions "$new"
  # Alt+Space belongs to the window menu until the extension asks for it; give it back if it is still taken away
  if [ "$(gsettings get org.gnome.desktop.wm.keybindings activate-window-menu 2>/dev/null)" = "@as []" ]; then
    gsettings reset org.gnome.desktop.wm.keybindings activate-window-menu
  fi
fi
if [ "$purge" = 1 ]; then
  rm -rf "$HOME/.config/hestia" "$share/hestia" "$share/lifestream"
  echo "Hestia is uninstalled, and its settings and data are deleted."
else
  echo "Hestia is uninstalled. Your settings, data and home repository were left alone (--purge deletes settings and data)."
fi
echo "Log out and in once so GNOME forgets the extension."
