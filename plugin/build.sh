#!/usr/bin/env bash
# Builds the S2V Viewer VST3 and installs it in the shared VST3 folder.
# Needs rustup (gnu toolchain) + dlltool/as in C:\s2vbin (see NOTES.txt).
set -euo pipefail
cd "$(dirname "$0")"
export PATH="/c/s2vbin:$PATH"

cargo build --release

NAME="S2V Viewer"
DLL="target/release/s2v_viewer.dll"

# One install location only: the shared VST3 folder every host scans.
# Override with S2V_VST3_ROOT if your host looks elsewhere.
VST3_ROOT="${S2V_VST3_ROOT:-${PROGRAMFILES:-C:/Program Files}/Common Files/VST3}"
VST3_ROOT="${VST3_ROOT//\\//}"
INSTALLED="$VST3_ROOT/$NAME.vst3/Contents/x86_64-win/$NAME.vst3"

# A freshly written 18 MB DLL can be held by Windows for a moment (indexer or
# antivirus), which makes copying fail with "Device or resource busy". Retrying
# a few times is enough - it is not a lock held by the host.
copy_retry() {
    local src="$1" dst="$2" attempt
    for attempt in 1 2 3 4 5; do
        if cp "$src" "$dst" 2>/dev/null; then
            return 0
        fi
        echo "  copy failed (attempt $attempt), retrying in 2 s..."
        sleep 2
    done
    cp "$src" "$dst"   # last attempt: show the real error if it still fails
}

# Older builds installed per user; the plugin now lives in one place only.
OLD="${LOCALAPPDATA:-$USERPROFILE/AppData/Local}/Programs/Common/VST3/$NAME.vst3"
OLD="${OLD//\\//}"
if [ -d "$OLD" ]; then
    rm -rf "$OLD" && echo "removed old per-user copy: $OLD"
fi
rm -rf "dist"

# The binary inside the bundle must have the same name as the bundle itself,
# otherwise hosts do not see the plugin.
mkdir -p "$(dirname "$INSTALLED")" 2>/dev/null || true
rm -f "$INSTALLED" 2>/dev/null || true
if ! copy_retry "$DLL" "$INSTALLED"; then
    echo
    echo "Cannot write to $VST3_ROOT (needs administrator rights)."
    echo "Run this once from an elevated shell, or give the folder write access:"
    echo "  icacls \"${VST3_ROOT//\//\\}\" /grant \"${USERNAME}:(OI)(CI)M\""
    exit 1
fi

echo "Done: $INSTALLED"

# A running host keeps the old module in memory: a VST3 is loaded once per
# session. Close Waveform completely before testing.
if tasklist //FI "IMAGENAME eq Waveform.exe" 2>/dev/null | grep -qi "Waveform.exe"; then
    echo "NOTE: Waveform is still running. Close it completely, otherwise the old version stays active."
fi
