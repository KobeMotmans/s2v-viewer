# S2V Viewer

VST3-plugin voor Waveform (en andere VST3-hosts) die meescrollt met je audiotracks:
in het venster zie je de partituur op de maat die op dat moment klinkt. Ontbrekende
partijen kan de plugin zelf spelen.

De plugin is één bestand: `S2V Viewer.vst3`. Geen Python, geen los script, geen
toolchain nodig bij de gebruiker.

## Wat hij doet

- Toont de score als **één doorlopende strook**: pagina's onder elkaar, met de lege
  paginamarges weggesneden, zodat er bij een paginawissel geen gat valt.
- De cursor volgt play, pauze, seek en loop van de host.
- Per partij twee schakelaars: **toon** (in beeld) en **klank** (in de export/MIDI).
- **Plugin-audio**: speelt de partijen die Waveform zelf niet heeft, met volume.
  De MIDI wordt bij het laden één keer offline naar samples gerenderd, dus
  sample-exact ook na seek en loop.
- Venster is vrij te vergroten (minimaal 480×320).

## Wat je nodig hebt

| | |
|---|---|
| Besturingssysteem | Windows x64 |
| Host | een VST3-host, getest met Waveform 13 |
| Renderaar | **MuseScore 3 of 4** (zie hieronder) |
| Klank | een `.sf3`-soundfont (gezocht via `S2V_SOUNDFONT`, dan `soundfont.sf3` in de datamap, dan bij MuseScore) |

Zonder soundfont werkt het notenbeeld gewoon; alleen "Plugin-audio" doet dan niets
en zegt dat in het venster.

### MuseScore 3 en 4

De plugin zoekt MuseScore via `S2V_MUSESCORE`, dan de gewone installatiemappen,
dan `PATH`. Staat `S2V_MUSESCORE` gezet, dan wordt alleen dat programma gebruikt.

| bestand | beide geïnstalleerd | alleen MuseScore 3 | alleen MuseScore 4 |
|---|---|---|---|
| MuseScore 3-bestand | **MuseScore 3**, geen omzetting | MuseScore 3 | MuseScore 4 zet om naar 4.x |
| MuseScore 4-bestand | MuseScore 4 | **foutmelding**: 3 kan 4 niet lezen | MuseScore 4 |

Een 3.x-bestand gaat dus bij voorkeur naar MuseScore 3: dan wordt er niets
omgezet en blijft de layout zoals in je bestand. Wil je toch via versie 4
renderen, zet `S2V_MUSESCORE` op het pad van `MuseScore4.exe`.

MuseScore 3 en 4 werken allebei, maar anders. MuseScore 4 heeft een
zichtbaarheidsvlag per staf (`<isStaffVisible>`) en een demp-instelling in
`audiosettings.json`; die gebruikt de plugin daar. MuseScore 3 negeert beide
(elf varianten getest, aantal pagina's bleef 15) en heeft een eigen dempontwerp
(`<mute>` in `<Channel>`). Daarom doet de export het bij versie 3 anders:

- **verbergen** = de partij gaat uit de werkversie (`<Part>` plus de
  bijbehorende `<Staff>`) en de overgebleven staven worden opnieuw genummerd
  vanaf 1 (getest: partijen 1, 4 en 5 verborgen geeft 5 pagina's). Zonder dat
  hernummeren segfault MuseScore 3 (0xC0000005) zodra de eerste partij weg is;
  alleen de laatste partij weglaten ging wel goed. De klank komt uit een aparte
  MIDI-export van de volledige score, dus een verborgen partij kan gewoon
  blijven klinken;
- **dempen** = de noten van die partij worden uit de MIDI gehaald, net als bij
  versie 4;
- een 3.x-bestand bevat elke partij twee keer (10 blokken voor 5 partijen); die
dubbele worden herkend aan hun stafnummers en overgeslagen;
- zo'n bestand bevat achteraan ook de losse partijen als extra
  `<Score>`-blokken. Die worden uit de werkversie weggelaten: een `<Staff>` die
  per ongeluk ook daaruit verdween liet MuseScore 3 crashen (0xC0000005).

De melding noemt altijd het bestand, het formaat, welke MuseScore gevonden is en
wat je kunt doen — geen "code 1" zonder uitleg.

### Onthouden per project en track

Score en partijschakelaars gaan mee in de pluginstatus van de host, niet in een
gedeeld bestand. Zet je de plugin in twee tracks met elk een andere score, dan
onthoudt elke track de zijne, zolang de host de pluginstatus opslaat (Waveform
doet dat bij het opslaan van het project). Zonder opgeslagen projectstand valt
hij terug op de laatst gebruikte score uit `ui.json`.

De pagina's staan standaard als papier (zwart op wit). Met het vinkje **donker**
in de kop worden ze omgedraaid, ook als MuseScore zelf in een donker thema
exporteer­de.

## Installeren

Kopieer `S2V Viewer.vst3` naar je VST3-map, bijvoorbeeld:

```
%LOCALAPPDATA%\Programs\Common\VST3\S2V Viewer.vst3
```

De binary binnen de bundel moet dezelfde naam hebben als de bundel zelf
(`Contents/x86_64-win/S2V Viewer.vst3`), anders ziet de host hem niet.

## Gebruiken

1. In de plugin: **Score kiezen...** en een `.mscz` of `.mscx` aanwijzen.
2. De plugin exporteert naar `%LOCALAPPDATA%\ScoreToVideo` en toont de score.
3. Vink bij de partijen aan wat je in beeld wil en wat de plugin mag spelen.
4. **Toepassen** exporteert opnieuw. Is er niets veranderd, dan slaat hij het over
   ("Al bijgewerkt"); **Opnieuw exporteren** forceert het wel.

## Zonder host exporteren

Dezelfde code zit in `s2v_export.exe`:

```
s2v_export "H:\muziek\score.mscz"
s2v_export score.mscz --hide 4,5 --mute 4 --out "D:\uit"
s2v_export score.mscz --dpi 300 --force
```

## Logbestand

```
%LOCALAPPDATA%\ScoreToVideo\log.txt      (draait om bij 512 kB naar log.1.txt)
```

Elke export schrijft daar wat hij doet: welke score, welke partijen, welke
MuseScore, elke gestarte opdracht met exitcode en tijdsduur, de laatste regels
stderr bij een fout, en de afloop. Een fout staat er als één regel
`EXPORT MISLUKT: ...`.

MuseScore geeft soms exitcode 1 terwijl het bestand er wel staat. Dat is geen
fout: de export gaat door als de uitvoer bestaat en schrijft `LET OP ...` in het
log.

## Bouwen

Vereist Rust (gnu-toolchain) en, voor het linken op Windows, `dlltool.exe` + `as.exe`
in `C:\s2vbin` (zie `plugin/LEESMIJ.txt`).

```
./plugin/build.sh
```

Dat bouwt de plugin en `s2v_export.exe`, en installeert de bundel in
`%LOCALAPPDATA%\Programs\Common\VST3\S2V Viewer.vst3`.

## Hoe het in elkaar zit

| bestand | inhoud |
|---|---|
| `plugin/src/lib.rs` | plugin zelf: transport, tekenen van de strook, part-schakelaars, audio, venster |
| `plugin/src/export.rs` | de export: mscz uit- en inpakken, partijen, werkversie, mpos, tijden, MIDI-kanalen, manifest, log |
| `plugin/src/bin/s2v_export.rs` | commandoregel-tool om dezelfde export te draaien |

Alleen het notenbeeld, de maatposities en de MIDI komen van MuseScore; al het
andere gebeurt in Rust. De export werkt in een eigen map in `%TEMP%` en ruimt die
altijd op, ook bij een fout.

## Grenzen

- Binnen een maat beweegt de cursor gelijkmatig over de maatbreedte; MuseScore
  levert per maat een starttijd, geen nootposities.
- De weergave toont het paginabeeld zoals MuseScore het renderde.
- MuseScore is nodig om te exporteren; afspelen kan pas zonder als de export als
  pakket wordt meegegeven (nog niet gebouwd).
