# SpaceZip

Een extractor voor zip, RAR, 7z en tar die tijdens het uitpakken het al verwerkte deel van het archief van schijf kan vrijgeven (hole punching). Daardoor is het piekgebruik ongeveer max(archief, uitvoer) in plaats van archief plus uitvoer. Handig als je een groot archief wilt uitpakken op een schijf die daar eigenlijk te vol voor is.

Werkt op Windows (NTFS, via `FSCTL_SET_ZERO_DATA`) en Linux (ext4, xfs, btrfs, tmpfs, via `fallocate` met `FALLOC_FL_PUNCH_HOLE`). Formaten: zip (ook zip64), RAR 1.3 tot en met 7, 7z, tar, tar.gz, tar.xz, tar.zst, tar.bz2, losse `.gz`-, `.xz`-, `.zst`- en `.bz2`-bestanden, en gesplitste sets (`naam.001`, `naam.002`, ...). Alles wordt herkend aan de inhoud.

## Installeren (Windows)

Download [`release/Setup.exe`](release/Setup.exe) en dubbelklik erop.

`Setup.exe` is hetzelfde programma als `spacezip.exe`, alleen met een andere naam en gemarkeerd als vensterprogramma, zodat er geen opdrachtvenster verschijnt. Er zit geen script of uitpakstap in. Een exe met "setup" in de naam start bij een dubbelklik de installatie. Er opent een venster waarin je kiest:

1. de opties in het rechtermuisklikmenu van archieven (op Windows 11 ook in het hoofdmenu),
2. de installatiemap toevoegen aan je PATH.

Setup kopieert het programma naar `%LOCALAPPDATA%\Programs\SpaceZip` en markeert die kopie weer als consoleprogramma, zodat `spacezip` in een terminal gewoon werkt. Verwijderen via "Apps en onderdelen" opent hetzelfde venster (via `rundll32` en de shell-DLL, ook zonder opdrachtvenster).

Alles is alleen voor jouw account, er zijn geen beheerdersrechten nodig. Daarna staat SpaceZip in "Apps en onderdelen", waar je het ook weer kunt verwijderen. Verwijderen kan ook met `spacezip uninstall`. Dat haalt de PATH-regel, het menu, de vermelding en `spacezip.exe` weg; andere bestanden in de installatiemap blijven staan.

Zonder vragen, bijvoorbeeld in een script:

```powershell
.\Setup.exe install --yes
```

Met `--dir <map>` kies je een andere installatiemap, en met `--no-path` of `--no-context-menu` sla je een onderdeel over.

`Setup.exe` bouw je zelf met `installer\build-setup.ps1`. Dat draait `cargo build --release`, kopieert `spacezip.exe` naar `target\release\Setup.exe` en markeert die kopie als vensterprogramma. Kopieer hem naar `release\Setup.exe` om hem mee te committen.

## Bouwen

```powershell
cargo build --release
```

Het programma staat daarna in `target\release\spacezip.exe` (op Linux `target/release/spacezip`).

## Gebruik

```powershell
spacezip [OPTIES] <archief> <doelmap>
spacezip [OPTIES] --here <archief>
spacezip [OPTIES] --to-folder <archief>
spacezip install [--yes] [--dir <map>] [--no-path] [--no-context-menu]
spacezip uninstall [--yes] [--dir <map>]
spacezip install-context-menu [--dry-run]
spacezip uninstall-context-menu
```

| Optie | Betekenis |
|---|---|
| `--consume` | Geef het archief tijdens het uitpakken vrij en verwijder het aan het eind. |
| `-y`, `--yes` | Geen bevestigingsvraag voor `--consume` (verplicht als er geen terminal is). |
| `--overwrite` | Overschrijf bestaande bestanden in de doelmap. |
| `--allow-solid` | Sta `--consume` toe op een solid RAR-archief (zie hieronder). |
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

Dit zet drie opties in het rechtermuisklikmenu van alle ondersteunde archieftypen: "SpaceZip: Hier uitpakken", "SpaceZip: Uitpakken naar map" en "SpaceZip: Uitpakken en archief verwijderen". De laatste vraagt in het venster altijd om bevestiging (er staat bewust geen `--yes` in het commando). Op Windows 11 staan deze klassieke opties onder "Meer opties weergeven".

### Windows 11: direct in het menu

Setup.exe zet SpaceZip op Windows 11 ook in het hoofdmenu, als submenu "SpaceZip" met dezelfde drie opties. Windows 11 laat daar alleen een shell-extensie toe van een app met een pakket-identiteit. Daarom zijn er twee onderdelen:

- `shell/`: een kleine DLL in Rust die `IExplorerCommand` implementeert. Die pakt zelf niets uit, maar start `spacezip.exe` naast de DLL met dezelfde argumenten als het klassieke menu.
- `installer/sparse/`: een sparse MSIX-pakket met alleen een manifest en een logo. Het wijst de installatiemap aan als "external location". Windows installeert zo'n pakket alleen als het ondertekend is. `installer\make-msix.ps1` maakt daarvoor eenmalig een eigen certificaat `CN=SpaceZip` in `Cert:\CurrentUser\My` van de bouw-pc (de sleutel is niet exporteerbaar) en tekent het pakket. Setup.exe zet het publieke deel eenmalig in "Vertrouwde personen" van de computer; daarvoor vraagt Windows een keer om toestemming (UAC). Het pakket zelf wordt alleen voor de huidige gebruiker geregistreerd. Bij verwijderen blijft het certificaat vertrouwd; weghalen kan als beheerder met `certutil -delstore TrustedPeople <thumbprint>` (zie `installer\sparse\SpaceZip.thumbprint`).

Beide zitten in `spacezip.exe` als `installer\build-setup.ps1` de exe bouwt. `spacezip uninstall` verwijdert het pakket weer. De DLL wordt in de tests geladen zoals Verkenner dat doet (zonder registratie). Na een wijziging van het manifest maakt `installer\make-msix.ps1` het pakket opnieuw (daarvoor is de Windows SDK nodig).

### Voortgangsvenster

Vanuit het menu start SpaceZip met `--popup`: geen consolevenster, maar een klein venster met een sterrenhemel, een voortgangsbalk, snelheid, resterende tijd en het huidige bestand. Rechts staat het archief als planeet; bij "Uitpakken en archief verwijderen" krimpt die mee met wat er van het archief over is. Bij die optie vraagt het venster eerst om bevestiging. Tijdens het uitpakken kan het venster niet worden gesloten, omdat stoppen halverwege een deels vrijgegeven archief zou achterlaten. Aan het eind kun je de map openen.

- Er wordt alleen geschreven onder `HKCU\Software\Classes\SystemFileAssociations\.zip\shell\SpaceZip.*` (en hetzelfde voor `.rar`): alleen voor de huidige gebruiker, geen admin nodig. `SystemFileAssociations` is gekozen in plaats van `.zip\shell`, omdat Explorer verbs op `.zip\shell` negeert zodra `.zip` een ProgID heeft (standaard `CompressedFolder`).
- `--dry-run` toont alle sleutels en waarden zonder iets te wijzigen.
- `spacezip uninstall-context-menu` verwijdert alleen deze sleutels.
- Het commando bevat het pad van de exe op het moment van installeren. Verplaats je de exe, installeer dan opnieuw.
- De omgevingsvariabele `SPACEZIP_REGISTRY_ROOT` vervangt `Software\Classes` door een ander pad onder HKCU. De tests gebruiken dat en raken de echte `Software\Classes` nooit aan.

## Gedrag en veiligheid

- Versleutelde entries, symbolische links en paden die buiten de doelmap zouden komen (zoals `../`) worden overgeslagen met een melding. Een pad met een leidende `/` wordt binnen de doelmap geplaatst.
- Bestaande bestanden worden zonder `--overwrite` niet aangeraakt. Dubbele namen in het archief (ook namen die alleen in hoofdletters verschillen; dat geldt ook op Linux, als voorzichtige keuze) houden zonder `--overwrite` de eerste versie, met `--overwrite` de laatste. Bij exact gelijke namen toont de zip-bibliotheek alleen de laatste versie; spacezip meldt dat.
- Met `--consume` controleert spacezip vooraf alle entries. Als er ook maar een zou worden overgeslagen, weigert het programma te starten en blijft het archief onaangeroerd, want die data zou anders verloren gaan. Ook een bestandssysteem zonder hole punching wordt vooraf herkend, zonder data aan te raken.
- Elk bestand wordt volledig uitgepakt en op CRC gecontroleerd. Een achtergrondthread schrijft het daarna definitief naar schijf (`sync_all`). Een deel van het archief wordt pas vrijgegeven als alle bestanden tot en met dat deel definitief op schijf staan. Doordat dit op de achtergrond gebeurt, loopt het wegschrijven gelijk op met het uitpakken van het volgende bestand. De hoeveelheid archief die op een sync wacht is begrensd (1/16 van het archief, tussen 1 en 256 MiB), dus de piek ligt hooguit zoveel hoger.
- Gaat er halverwege iets mis, dan stopt spacezip met exitcode 4 en meldt welk deel van het archief al gewist is. Het archief wordt dan niet verwijderd.
- Hervatten: start dezelfde opdracht opnieuw, naar dezelfde doelmap. Dat werkt ook na een crash of stroomstoring. Het archief zelf is het logboek: spacezip geeft alleen vrij wat al veilig op schijf staat. Wat al gewist is, is dus klaar en wordt overgeslagen. Wat er nog staat wordt opnieuw uitgepakt, en een half geschreven bestand uit de vorige run wordt daarbij overschreven. Een andere doelmap wordt geweigerd. Dit werkt voor zip, tar, niet-solid RAR en niet-solid 7z. Bij solid archieven, gecomprimeerde streams en meerdelige RAR-sets kan de rest na een afbreking niet meer worden uitgepakt.

## 7z, tar en gecomprimeerde bestanden

- 7z wordt gelezen met [sevenz-rust2](https://crates.io/crates/sevenz-rust2), tar met [tar](https://crates.io/crates/tar), gzip met flate2 (zlib-rs), xz met lzma-rust2 en bzip2 met libbz2-rs. Allemaal puur Rust; alleen zstd gebruikt de C-bibliotheek (feature `zstd`, standaard aan).
- tar: na elk bestand wordt het archief tot het eind van dat bestand vrijgegeven. Een afgebroken tar is daarna nog leesbaar vanaf het volgende bestand.
- Gecomprimeerde streams (tar.gz, tar.xz, tar.zst, tar.bz2 en losse `.gz`/`.xz`/`.zst`/`.bz2`) en solid 7z: de decoder leest van voor naar achter, dus spacezip geeft het archief vrij tot waar die heeft gelezen. Dat gebeurt ook midden in een groot bestand, elke 256 MB na een sync. Een losse `schijf.img.xz` van 50 GB heeft dus ook geen ruimte voor twee kopieën nodig. Omdat een stream niet halverwege te herstarten is, vraagt `--consume` hier om `--allow-solid`.
- 7z: het begin (signatuurheader) en de header aan het eind blijven staan tot alles eruit is.
- Gesplitste sets (`naam.7z.001`, `naam.zip.001`, ...): geef het `.001`-bestand op. De delen worden als een geheel gelezen; met `--consume` verdwijnt elk deel zodra het helemaal verwerkt is.
- "Uitpakken naar map" haalt alle archiefextensies weg: `foto.tar.gz`, `foto.7z.001` en `foto.part1.rar` worden de map `foto`.

## RAR

- RAR wordt gelezen met [rars](https://crates.io/crates/rars) (puur Rust, Apache-2.0). Er is dus geen UnRAR, C-compiler of WinRAR nodig. rars controleert de checksum van elk bestand.
- Bij `--consume` geeft spacezip per bestand alleen de data vrij. De kleine headers ertussen blijven tot het eind staan, omdat een RAR-lezer alle headers vanaf het begin leest. Zo blijft een afgebroken archief leesbaar en is de rest te redden. Dat kost tijdens het uitpakken hooguit één allocatie-eenheid (64 KB) per bestand extra.
- Solid archieven: elk bestand is gecomprimeerd tegen de bestanden ervoor. Vrijgeven werkt daar ook, maar gaat er halverwege iets mis, dan zijn de resterende bestanden niet meer uit te pakken. Daarom weigert `--consume` een solid archief tenzij je `--allow-solid` meegeeft.
- Meerdelige archieven (`.part1.rar`, `.r00`): geef het eerste deel op. Met `--consume` (en `--allow-solid`, omdat een set niet halverwege kan herstarten) verdwijnt elk volume zodra het helemaal verwerkt is.
- RAR 1.3/1.4: normaal uitpakken werkt, `--consume` niet.
- Versleutelde bestanden worden overgeslagen, net als bij zip. Archieven met versleutelde bestandsnamen (`rar -hp`) kunnen niet worden geopend.
- Symbolische links en andere verwijzingen (RAR5 redirection records) worden overgeslagen met een melding.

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

RAR, zelfde bestanden, ingepakt door WinRAR 7.10 (`rar a -ma5 -m1`, niet-solid): 2,0 GB archief. Twee runs per tool, `bench\run.ps1 -Archive big.rar`:

| Tool | Wandtijd (s) | CPU (s) |
|---|---|---|
| `spacezip` | 15,2 / 17,2 (25,0 in een losse meting) | 5,8 / 5,9 |
| `spacezip --consume` | 37,4 / 31,3 direct na een kopie van 2 GB; 23,2 na 120 s pauze | 6,5 tot 7,4 |
| `7z x` | 21,2 / 19,1 | 5,0 / 5,6 |
| `tar -xf` (bsdtar) | 22,2 / 23,2 | 7,7 / 8,0 |
| `rar x` (WinRAR) | 28,2 / 24,2 | 7,4 / 7,7 |

Piek bij `--consume`: 2,66 tot 2,68 GB, tegen 4,60 GB (A+B). Per bestand alleen de data vrijgeven (zoals bij RAR) of aaneengesloten (zoals bij zip) maakte in een aparte meting geen meetbaar verschil.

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

De tests maken hun zip-, RAR-, 7z- en tar-bestanden zelf aan (onder `target\tmp`; RAR4 en RAR5 met de writer van rars). Daarnaast staan in `tests\fixtures\rar` een paar kleine archieven die met WinRAR 7.10 zijn gemaakt (normaal, solid, met een versleuteld bestand, en meerdelig), met `make.ps1` om ze opnieuw te maken. De tests controleren onder meer: identieke uitvoer in beide modi, zip64, data descriptors, versleutelde entries, symlinks, padtraversal, dubbele namen, bestaande bestanden, een kapotte entry halverwege `--consume`, dat de piek bij `--consume` lager is dan A+B en het archief na afloop nagenoeg niets meer op schijf inneemt, gesplitste sets, en hervatten na een gesimuleerde crash (met een half geschreven bestand) voor zip, tar, RAR en 7z. `tests\popup.rs` tekent elke fase van het voortgangsvenster naar PNG in `target\popup-snapshots`. De contextmenu- en installertests schrijven alleen onder een tijdelijke `HKCU\Software\SpaceZipTest_*` (via `SPACEZIP_REGISTRY_ROOT` en `SPACEZIP_REGISTRY_PREFIX`) en in de testmap, en ruimen die weer op. De installertest doet een volledige installatie met een kopie als `Setup.exe` en verwijdert die daarna met de geïnstalleerde exe zelf, zoals "Apps en onderdelen" dat doet.

## Beperkingen

- RAR 1.3/1.4 werkt niet met `--consume`.
- Hervatten na een afbreking werkt niet voor solid archieven, gecomprimeerde streams en meerdelige RAR-sets.
- Een half uitgepakt archief terugzetten naar een normaal archief (`restore` in hatchzip) bestaat niet; hervatten maakt het meestal overbodig.
- Bij een gecomprimeerde tar leest spacezip het archief twee keer: eerst om de lijst te maken (zodat alle namen vooraf gecontroleerd worden), daarna om uit te pakken.
- Een los gecomprimeerd bestand heeft geen bekende grootte vooraf; de voortgang toont daar alleen hoeveel er al is uitgepakt.
- FAT en exFAT ondersteunen geen hole punching; `--consume` weigert daar vooraf.
- Geen wachtwoordondersteuning voor versleutelde entries.
- Geen parallel uitpakken.
