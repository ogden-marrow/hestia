# shellcheck shell=bash
# Sourced by every test script that runs Hestia: on a signed-in computer a test must never reach the real keyring, the real
# sign-in or a real token. A temporary HOME is not enough for that: the keyring answers over the session bus.
export DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent/hestia-test-bus"
export GH_CONFIG_DIR=/nonexistent
unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN HESTIA_GITHUB_API HESTIA_GITHUB_WEB
# and a data or settings folder named by the session would be the real one whatever HOME says
unset XDG_DATA_HOME XDG_CONFIG_HOME XDG_STATE_HOME XDG_CACHE_HOME
