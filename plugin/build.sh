#!/usr/bin/env bash
# Bouwt de ScoreToVideo VST3 en installeert hem waar Waveform hem vindt.
# Vereist: rustup (gnu-toolchain) + dlltool/as in C:\s2vbin (zie LEESMIJ.txt).
set -euo pipefail
cd "$(dirname "$0")"
export PATH="/c/s2vbin:$PATH"

cargo build --release

NAME="S2V Viewer"
DLL="target/release/s2v_viewer.dll"
# VST3-map van de huidige gebruiker. LOCALAPPDATA is een Windows-pad; bash wil
# slashes, dus die zetten we om.
VST3_ROOT="${LOCALAPPDATA:-$USERPROFILE/AppData/Local}/Programs/Common/VST3"
USER_VST3="${VST3_ROOT//\\//}"
INSTALLED="$USER_VST3/$NAME.vst3/Contents/x86_64-win/$NAME.vst3"

# Een net geschreven DLL van 18 MB kan Windows even vasthouden (indexering of
# antivirus); dan faalt kopiëren met "Device or resource busy". Een paar keer
# opnieuw proberen is genoeg - het is geen echte lock van de host.
copy_retry() {
    local src="$1" dst="$2" poging
    for poging in 1 2 3 4 5; do
        if cp "$src" "$dst" 2>/dev/null; then
            return 0
        fi
        echo "  kopiëren lukte niet (poging $poging), opnieuw over 2 s..."
        sleep 2
    done
    cp "$src" "$dst"   # laatste poging: laat de fout zien als het echt niet gaat
}

# De binary binnen de bundel moet dezelfde naam hebben als de bundel zelf,
# anders ziet Waveform hem niet als plugin. Eerst installeren: dat is het punt.
mkdir -p "$(dirname "$INSTALLED")"
rm -f "$INSTALLED"
copy_retry "$DLL" "$INSTALLED"

# Losse kopie om weg te geven. Lukt die niet (bestandslock op dist), dan is dat
# geen reden om de installatie als mislukt te beschouwen.
mkdir -p "dist/$NAME.vst3/Contents/x86_64-win"
cp "$DLL" "dist/$NAME.vst3/Contents/x86_64-win/$NAME.vst3" 2>/dev/null \
    || echo "  (dist niet bijgewerkt: bestand in gebruik)"

echo "Klaar: $INSTALLED"

# Draait Waveform nog, dan houdt die de oude module in het geheugen: een host
# laadt een VST3 maar één keer per sessie. Sluit Waveform helemaal voor je test.
if tasklist //FI "IMAGENAME eq Waveform.exe" 2>/dev/null | grep -qi "Waveform.exe"; then
    echo "LET OP: Waveform draait nog. Sluit het volledig, anders blijft de oude versie actief."
fi
