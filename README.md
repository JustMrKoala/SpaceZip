# SpaceZip

Een zip-extractor die tijdens het uitpakken het al verwerkte deel van het archief van schijf kan vrijgeven (hole punching). Daardoor is het piekgebruik ongeveer max(archief, uitvoer) in plaats van archief plus uitvoer. Handig als je een groot archief wilt uitpakken op een schijf die daar eigenlijk te vol voor is.

Werkt op Windows (NTFS, via `FSCTL_SET_ZERO_DATA`) en Linux (ext4, xfs, btrfs, tmpfs, via `fallocate` met `FALLOC_FL_PUNCH_HOLE`). Alleen zip.

## Installeren (Windows)

Download `Setup.exe` uit de [releases](https://github.com/JustMrKoala/SpaceZip/releases) en dubbelklik erop.

De installer kopieert het programma naar `%LOCALAPPDATA%\Programs\SpaceZip` en vraagt per stap of je de PATH-regel en het rechtermuisklikmenu wilt. Het werkt zonder beheerdersrechten. Verwijderen kan met `.\install.ps1 -Uninstall` uit de map waar `install.ps1` staat (die zit in `Setup.exe` en wordt tijdens het installeren uitgepakt, of je kunt hem uit deze repo halen).

Het Setup.exe bouw je zelf met `installer\build-setup.ps1` (na `cargo build --release`). Dat gebruikt IExpress, dat in Windows zit.

## Bouwen

```powershell
cargo build --release
```

Het programma staat daarna in `target\release\spacezip.exe` (op Linux `target/release/spacezip`).

## Gebruik

```powershell
spacezip [OPTIES] <archief.zip> <doelmap>
spacezip [OPTIES] --here <archief.zip>
spacezip [OPTIES] --to-folder <archief.zip>
spacezip install-context-menu [--dry-run]
spacezip uninstall-context-menu
```

| Optie | Betekenis |
|---|---|
| `--consume` | Geef het archief tijdens het uitpakken vrij en verwijder het aan het eind. |
| `-y`, `--yes` | Geen bevestigingsvraag voor `--consume` (verplicht als er geen terminal is). |
| `--overwrite` | Overschrijf bestaande bestanden in de doelmap. |
| `-q`, `--quiet` | Geen voortgang, alleen de samenvatting en fouten. |
| `--here` | Pak uit in de map waar het archief staat. |
| `--to-folder` | Pak uit naar een nieuwe map naast het archief, met de naam van het archief. |
| `--pause` | Wacht aan het eind op Enter, zodat een venster uit het contextmenu open blijft. |
| `-h`, `--help` | Hulp tonen. |
| `-V`, `--version` | Versie tonen. |

### Voorbeeld

Normaal uitpakken, het archief blijft staan:

```powershell
spacezip groot.zip .\uit
```

Uitpakken terwijl het archief verdwijnt (gebruik bij voorkeur een kopie, of alleen een archief dat je niet meer nodig hebt):

```powershell
spacezip --consume --yes groot.zip .\uit
```

Na afloop toont spacezip de logische grootte van het archief, het aantal uitgepakte bytes, de piek die je normaal zou hebben (A+B) en de gemeten piek.

## Rechtermuisklikmenu (Windows)

```powershell
spacezip install-context-menu --dry-run
```

```powershell
spacezip install-context-menu
```

Dit zet drie opties in het rechtermuisklikmenu van `.zip`-bestanden: "SpaceZip: Hier uitpakken", "SpaceZip: Uitpakken naar map" en "SpaceZip: Uitpakken en archief verwijderen". De laatste vraagt in het venster altijd om bevestiging (er staat bewust geen `--yes` in het commando). Op Windows 11 staan ze onder "Meer opties weergeven".

- Er wordt alleen geschreven onder `HKCU\Software\Classes\SystemFileAssociations\.zip\shell\SpaceZip.*`: alleen voor de huidige gebruiker, geen admin nodig. `SystemFileAssociations` is gekozen in plaats van `.zip\shell`, omdat Explorer verbs op `.zip\shell` negeert zodra `.zip` een ProgID heeft (standaard `CompressedFolder`).
- `--dry-run` toont alle sleutels en waarden zonder iets te wijzigen.
- `spacezip uninstall-context-menu` verwijdert alleen deze drie sleutels.
- Het commando bevat het pad van de exe op het moment van installeren. Verplaats je de exe, installeer dan opnieuw.
- De omgevingsvariabele `SPACEZIP_REGISTRY_ROOT` vervangt `Software\Classes` door een ander pad onder HKCU. De tests gebruiken dat en raken de echte `Software\Classes` nooit aan.

## Gedrag en veiligheid

- Versleutelde entries, symbolische links en paden die buiten de doelmap zouden komen (zoals `../`) worden overgeslagen met een melding. Een pad met een leidende `/` wordt binnen de doelmap geplaatst.
- Bestaande bestanden worden zonder `--overwrite` niet aangeraakt. Dubbele namen in het archief (ook namen die alleen in hoofdletters verschillen; dat geldt ook op Linux, als voorzichtige keuze) houden zonder `--overwrite` de eerste versie, met `--overwrite` de laatste. Bij exact gelijke namen toont de zip-bibliotheek alleen de laatste versie; spacezip meldt dat.
- Met `--consume` controleert spacezip vooraf alle entries. Als er ook maar een zou worden overgeslagen, weigert het programma te starten en blijft het archief onaangeroerd, want die data zou anders verloren gaan. Ook een bestandssysteem zonder hole punching wordt vooraf herkend, zonder data aan te raken.
- Elk bestand wordt volledig uitgepakt en op CRC gecontroleerd. Een achtergrondthread schrijft het daarna definitief naar schijf (`sync_all`). Een deel van het archief wordt pas vrijgegeven als alle bestanden tot en met dat deel definitief op schijf staan. Doordat dit op de achtergrond gebeurt, loopt het wegschrijven gelijk op met het uitpakken van het volgende bestand. De hoeveelheid archief die op een sync wacht is begrensd (1/16 van het archief, tussen 8 en 256 MiB), dus de piek ligt hooguit zoveel hoger.
- Gaat er halverwege iets mis, dan stopt spacezip met exitcode 4 en meldt welk deel van het archief al gewist is. Het archief wordt dan niet verwijderd. De resterende entries en de central directory zijn nog intact: draai opnieuw zonder `--consume` naar dezelfde doelmap om ze te redden.

## Exitcodes

| Code | Betekenis |
|---|---|
| 0 | Alles uitgepakt. |
| 1 | Klaar, maar een of meer entries zijn overgeslagen of mislukt. |
| 2 | Verkeerd gebruik (onbekende optie, ontbrekend argument, geen bevestiging). |
| 3 | Fout voordat er iets is gewijzigd (archief onleesbaar, `--consume` geweigerd, contextmenu niet te schrijven). |
| 4 | `--consume` is halverwege gestopt: het archief is deels vrijgegeven. |

## Prestaties

Gemeten op een Ryzen 5 3600 met 32 GB RAM (archief in de cache), Windows 11, NTFS. Testarchief van `examples/genbench.rs`: 2,2 GB archief, 2,58 GB uitgepakt, 2022 bestanden (16 x 112 MiB willekeurige data, 6 x 96 MiB tekst, 2000 kleine tekstbestanden). Script: `bench\run.ps1`, drie runs per tool, 8 s pauze ertussen.

| Tool | Wandtijd (s) | CPU (s) |
|---|---|---|
| `spacezip` | 14,0 / 22,0 / 14,0 | 12,0 tot 13,8 |
| `spacezip --consume` | 25,0 / 21,1 / 18,0 (direct na een kopie van 2,2 GB); 15,6 / 18,6 zonder die kopie | 13,5 tot 13,7 |
| `7z x` | 25,0 / 27,0 / 21,0 | 18,1 tot 19,3 (aparte meting) |
| `tar -xf` (bsdtar) | 13,1 / 14,0 / 15,0 | 9,5 tot 9,6 |

Piek bij `--consume`: 2,62 tot 2,69 GB, tegen 4,80 GB (A+B) bij normaal uitpakken.

De spreiding in wandtijd komt van de schijf (het wegschrijven van de vorige run). spacezip zit qua CPU iets boven tar en ruim onder 7z; de decompressie gebruikt al zlib-rs. Zie `PLAN.md` (stap 4) voor wat wel en niet geholpen heeft.

Bouwen voor Linux vanaf Windows (zonder C-compiler, daarom zonder zstd):

```powershell
$env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "rust-lld"; cargo test --target x86_64-unknown-linux-musl --no-default-features --no-run
```

Daarna draait `bench/linux_tests.sh` de testbinaries in WSL. Op een Linux-machine zelf werkt gewoon `cargo test`.

## Tests

```powershell
cargo test
```

De tests maken hun zip-bestanden zelf aan (onder `target\tmp`) en controleren onder meer: identieke uitvoer in beide modi, zip64, data descriptors, versleutelde entries, symlinks, padtraversal, dubbele namen, bestaande bestanden, een kapotte entry halverwege `--consume`, en dat de piek bij `--consume` lager is dan A+B en het archief na afloop nagenoeg niets meer op schijf inneemt. De contextmenutests schrijven alleen onder een tijdelijke `HKCU\Software\SpaceZipTest_*` en ruimen die weer op.

## Beperkingen

- Alleen zip. 7z en RAR zijn nog niet gebouwd.
- FAT en exFAT ondersteunen geen hole punching; `--consume` weigert daar vooraf.
- Geen wachtwoordondersteuning voor versleutelde entries.
- Geen parallel uitpakken.
