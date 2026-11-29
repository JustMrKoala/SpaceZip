# SpaceZip: plan

## Doel

Een zip-extractor (Windows eerst) die tijdens het uitpakken het al verwerkte deel van het archief van schijf haalt via hole punching. Zo is het piekgebruik ongeveer max(archief, uitvoer) in plaats van archief + uitvoer. Daarnaast een normale modus die zonder het archief te wijzigen uitpakt, zodat je beide kunt vergelijken.

## Huidige stand (2026-11-26)

- Stappen 1 tot en met 5 en 7 zijn klaar, van stap 6 de Linux-variant. 7z en RAR nog niet.
- Code: `src/lib.rs` (extractie, preflight, hole punching), `src/context_menu.rs` (registry), `src/main.rs` (CLI), tests in `tests/extract.rs`, `tests/cli.rs` en `tests/context_menu.rs`, gedeelde testhulp in `tests/common/mod.rs`. Benchmark: `examples/genbench.rs` en `bench/run.ps1`.
- `spacezip [OPTIES] <archief.zip> <doelmap>` met `--consume`, `--yes`, `--overwrite`, `--quiet`, `--help`, `--version`. Zie `README.md` voor gedrag en exitcodes.
- Methode: entries sorteren op header-offset, preflight (overslaan, conflicten, overlap), per entry uitpakken en `sync_all`, daarna `FSCTL_SET_ZERO_DATA` vanaf de naar 1 MiB afgeronde frontier tot het einde van de gecomprimeerde data.
- `test.zip` (105 MB archief, 200 MB uitgepakt): piek 314,7 MB normaal, 209,8 MB met `--consume`, SHA256 van alle 10 bestanden gelijk.
- Build: `cargo build --release`. Het pad is nu kort genoeg, een aparte `CARGO_TARGET_DIR` is niet meer nodig.

### Gemaakte keuzes
- Versleutelde entries: overslaan met een melding per entry en doorgaan (geen wachtwoordoptie). Met `--consume` weigert het programma vooraf.
- `--consume` vraagt interactief om "ja", of vereist `--yes` zonder terminal. Het archief wordt alleen verwijderd als alles goed ging. Een optie om eerst een kopie te maken is niet gebouwd, omdat dat de ruimtewinst tenietdoet.
- Bestaande bestanden en dubbele namen (hoofdletterongevoelig): zonder `--overwrite` blijft de eerste staan, met `--overwrite` wint de laatste.
- Exact dubbele namen verbergt de zip-crate zelf (alleen de laatste blijft zichtbaar). Dat wordt gedetecteerd via het aantal records in de End of Central Directory.

### Opgeloste fouten uit het prototype
- Na afloop bleef per entrygrens een allocatie-eenheid van het archief staan (512 KB bij 8 entries), omdat geen enkele punch die eenheid helemaal bedekte. Nu begint elke punch op de naar 1 MiB afgeronde frontier.
- De piek werd gemeten na het vrijgeven van een entry, dus te laag. Nu wordt gemeten na het schrijven en voor het vrijgeven.
- Een deels geconsumeerd archief kon niet in normale modus worden gered, omdat een onleesbare lokale header fataal was. Nu alleen in `--consume`.

## Bekende beperkingen van het prototype (oorspronkelijke lijst; 1 tot en met 5 en 7 zijn opgelost)

1. Versleutelde entries geven een fout en stoppen het hele proces.
2. Symlinks worden als gewone bestanden geschreven.
3. Overschrijven van bestaande bestanden gebeurt zonder vraag of waarschuwing.
4. `--consume` maakt het archief kapot. Bij een crash midden in het proces is er geen herstel en geen kopie.
5. De lokale header-lezing gaat via een tweede file-handle. Dat is correct, maar nog niet gedocumenteerd of getest bij zip64 en data descriptors.
6. Bestanden worden zonder buffering naar disk geschreven (io::copy op een File).
7. Geen tests (`cargo test`) en geen progress-output.
8. Alleen Windows (NTFS). De Linux-variant (`fallocate` met `FALLOC_FL_PUNCH_HOLE`) staat op de lijst maar is niet gebouwd.

## Stappen

### 1. Correctheid
- Versleutelde entries: duidelijke fout per entry en verder gaan met de rest, of een wachtwoordoptie toevoegen. Eerst beslissen wat de gebruiker wil.
- Symlinks: standaard overslaan met waarschuwing.
- Zip64 en data descriptors testen. De crate `zip` kan zip-bestanden schrijven, dus generatie van testdata kan in Rust of via PowerShell `Compress-Archive`.
- Duplicate namen en padtraversal (`enclosed_name` is al gebruikt) testen.

### 2. Veiligheid van `--consume`
- Bevestiging vragen of `--yes` vereisen, zodat niemand het per ongeluk uitvoert.
- Optie om het archief eerst te kopiëren, of om alleen te verwijderen als de extractie zonder fouten eindigt.
- Bij een fout midden in het proces een duidelijke melding geven dat het archief al deels is vrijgegeven.

### 3. Tests
- `cargo test` met tijdelijke zip-bestanden die in de test worden gegenereerd.
- Per test: hashes van de uitvoer vergelijken met de bronbestanden, en controleren dat bij `--consume` de allocated size van het archief na afloop nagenoeg nul is.
- Piekmeting als test: `GetCompressedFileSizeW` gedurende de run.

### 4. Performance
- Buffered writes (bijv. `BufWriter` of grotere copy-buffer).
- Meten met een groot archief (bijv. 2 GB) en vergelijken met `7z x` en `tar`. Pas optimaliseren als er een echte bottleneck is. De verwachte bottleneck is schijf en decompressie, niet de taal.
- Parallel uitpakken is verleidelijk, maar lastig met hole punching in volgorde. Niet in deze ronde.
- **Gedaan.** Meting en cijfers staan in `README.md` (Prestaties); generator `examples/genbench.rs`, script `bench/run.ps1`.
  - Nulmeting (2,2 GB archief): normaal 16,5 tot 20,9 s, `--consume` 26,6 tot 28,0 s, tar 14,2 s, 7z 19 tot 20 s.
  - Echte bottleneck gevonden: de `sync_all` per bestand in `--consume` kostte 10 s (zonder sync 17,6 s). Opgelost met een sync-thread: een deel van het archief wordt pas vrijgegeven als alle bestanden tot en met dat deel gesynchroniseerd zijn, en de hoeveelheid archief die op syncs wacht is begrensd (1/16 van het archief, 1 tot 256 MiB). Daarna 15,6 tot 18,6 s; piek op `test.zip` onveranderd (200,2 MB).
  - Buffered writes: schrijven gebeurde al in blokken van 256 KiB, een `BufWriter` voegt niets toe. De leesbuffer van het archief is van 8 KiB naar 1 MiB gegaan; effect valt binnen de meetspreiding.
  - LTO en `codegen-units = 1` geprobeerd: geen winst (CPU 11,7 tot 12,9 s), teruggedraaid.
  - Normale modus zit qua CPU ongeveer 15% boven tar (zlib-rs tegen zlib) en ruim onder 7z. Geen verdere optimalisatie, de wandtijd wordt door de schijf bepaald.

### 5. CLI
- `--help`, duidelijke exitcodes, en een voortgangsindicatie (aantal entries en bytes).
- Gebruiksmelding en README met een voorbeeld.

### 6. Overige formaten en platforms (later)
- Linux-variant via `fallocate`. **Gedaan** (zie "Stand stap 6" onderaan).
- 7z: packed streams hebben bekende offsets. Haalbaar met een crate of een eigen parser.
- RAR: **gedaan** (zie "Stand RAR" onderaan).

## Verificatie (vóór elke wijziging afronden)

```powershell
cargo build --release
.\target\release\spacezip.exe test.zip .\out_normal
.\target\release\spacezip.exe copy.zip .\out_consume --consume
```

Vergelijk daarna de hashes van `out_normal` en `out_consume` en noteer de gemeten piek. Gebruik altijd een kopie van het archief bij `--consume`.

### 7. Windows-integratie (rechtermuisklik, zoals WinRAR en 7-Zip)
- Doel: in de verkenner op een `.zip` met de rechtermuisklik de opties "Hier uitpakken" en "Uitpakken naar map" tonen, en daarnaast een optie voor `--consume`.
- Implementatie: een subcommando `spacezip install-context-menu` en `spacezip uninstall-context-menu` die registersleutels schrijven onder `HKCU\Software\Classes\.zip\shell` (alleen de huidige gebruiker, geen admin nodig). Het programma voert dit nooit zelf uit bij een gewone run.
- Een menuoptie voor `--consume` krijgt een duidelijke naam (bijv. "Uitpakken en archief verwijderen") en vraagt bij uitvoer om bevestiging.
- Het wijzigen van het register is een systeeminstelling. Installeren gebeurt alleen door de gebruiker zelf, na expliciete goedkeuring.
- Niet testen op de echte registry tijdens `cargo test`. Testen met een andere HKCU-root of alleen de gegenereerde commando's controleren.
- Pas als de gebruiker dit wil testen wordt de registry-installatie uitgevoerd.
- **Gedaan.** `spacezip install-context-menu [--dry-run]` en `uninstall-context-menu`. Sleutels onder `HKCU\Software\Classes\SystemFileAssociations\.zip\shell\SpaceZip.*` in plaats van `.zip\shell`, omdat Explorer verbs op `.zip\shell` negeert zolang `.zip` een ProgID heeft (standaard `CompressedFolder`). Menuopdrachten gebruiken de nieuwe opties `--here`, `--to-folder` en `--pause`; de verwijderoptie heeft geen `--yes`, dus het venster vraagt om "ja". Root aanpasbaar via `SPACEZIP_REGISTRY_ROOT` (moet een pad onder HKCU zijn). Getest in `tests/context_menu.rs` met een tijdelijke root `HKCU\Software\SpaceZipTest_*`; de echte `Software\Classes` is niet aangeraakt. Nog niet gedaan: installatie op de echte registry en een handmatige test in Explorer (wacht op de gebruiker).

### Stand stap 6 (Linux)
- `cfg(target_os = "linux")`: `fallocate` met `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE`, allocatie via `st_blocks * 512`. Ondersteuning wordt vooraf getest met een punch net voorbij het einde van het bestand (verandert niets, maar faalt met `EOPNOTSUPP` waar het niet kan). Andere Unix-systemen compileren, maar `--consume` weigert daar.
- `windows` is nu een Windows-only en `libc` een Unix-only dependency. zstd zit achter een eigen feature (standaard aan), omdat dat de enige C-afhankelijkheid is en cross-compileren zonder C-compiler anders niet lukt.
- Getest door te cross-compileren naar `x86_64-unknown-linux-musl` (met `rust-lld`, `--no-default-features`) en de testbinaries in WSL Ubuntu te draaien (`bench/linux_tests.sh`): alle 25 niet-Windows-tests slagen op tmpfs en op ext4. Op drvfs (`/mnt/c`) weigert `--consume` vooraf zonder iets te wijzigen.
- Niet gedaan: een native build op een echte Linux-machine (dus met zstd) en een meting van de piek op Linux buiten de tests.
- 7z: nog niet. RAR: zie hieronder.

### Stand RAR
- Decoder: `rars` 0.13 (puur Rust, Apache-2.0, zonder default features: geen writer, crypto of threads). Gekozen boven UnRAR (`unrar-ng-sys`, C++ met een eigen, niet-vrije licentie, en dan kan cross-compileren zonder C++-compiler niet meer) en boven `rar-rs` (jonger, minder gebruikt). Gemeten met een probe: rars leest per entry precies de `data_range`, in volgorde, nooit terug, en roept de callback voor entry i+1 pas aan als i gelezen en gecontroleerd is.
- Code: `src/rar.rs`. Formaat wordt herkend aan de signatuur (`detect_format`), niet aan de extensie. Dezelfde preflight, `Freer` (achtergrondsync) en hole punching als zip.
- Vrijgeven: per entry alleen de data (`Freer::push_data`), de headers blijven tot het eind staan. Zonder dat is een afgebroken RAR niet meer te openen (getest: ook 7-Zip niet), omdat de lezer alle headers vanaf het begin leest. Met de headers erin is de rest te redden met een gewone run naar dezelfde doelmap (getest voor RAR4 en RAR5).
- Solid: werkt, maar alleen met `--allow-solid`, omdat na een fout halverwege de rest niet meer te decoderen is (`ConsumeAborted { rescuable: false }`).
- Niet met `--consume`: meerdelige sets (normaal uitpakken werkt wel, via `extract_with_volumes`), RAR 1.3/1.4. Versleutelde entries: overgeslagen; `rar -hp` (versleutelde headers): niet te openen.
- Contextmenu ook voor `.rar` (`context_menu::EXTENSIONS`).
- Tests: `tests/rar.rs` met archieven van de rars-writer (RAR4 als "Rar29" en RAR5; WinRAR 7 kan geen RAR4 meer maken) en WinRAR 7.10-fixtures in `tests/fixtures/rar` (`make.ps1`).
- Open: `--consume` voor meerdelige sets (elk deel na afloop verwijderen), en een meting met een groter solid archief.

### Installer (Setup.exe)
- `Setup.exe` is een kopie van `spacezip.exe` (`installer\build-setup.ps1`). Met "setup" in de naam en zonder argumenten start het de installatie; daarnaast `spacezip install` en `spacezip uninstall`. Code in `src/install.rs`, registry-helpers in `src/registry.rs`.
- Installeert naar `%LOCALAPPDATA%\Programs\SpaceZip`, optioneel PATH (HKCU\Environment, type REG_EXPAND_SZ blijft behouden, daarna `WM_SETTINGCHANGE`) en contextmenu, en registreert in "Apps en onderdelen" (HKCU\...\Uninstall\SpaceZip).
- Uninstall vanuit de geïnstalleerde exe zelf: een verborgen `cmd` verwijdert na een paar seconden alleen `spacezip.exe` en daarna de map, maar alleen als die leeg is.
- De eerdere IExpress-versie met `install.ps1` is vervangen; die verborg het installatievenster (`ShowInstallProgramWindow=1`).
- Getest in `tests/install.rs` onder `SPACEZIP_REGISTRY_PREFIX` (testsleutel onder HKCU). Niet getest: de interactieve vragen met een echte dubbelklik, en installatie op de echte registry.

## Buiten scope voor nu

- Een GUI-venster (alleen het rechtermuisklikmenu hoort bij deze ronde).
- Ondersteuning voor FAT of exFAT (hole punching werkt daar niet).
