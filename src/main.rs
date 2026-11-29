use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use spacezip::{Error, Options, Progress, extract};

const EXIT_OK: u8 = 0;
const EXIT_PROBLEMS: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_FATAL: u8 = 3;
const EXIT_PARTLY_CONSUMED: u8 = 4;

const HELP: &str = "\
spacezip: pak een archief uit (zip, RAR, 7z, tar), optioneel terwijl het archief van schijf verdwijnt

GEBRUIK:
    spacezip [OPTIES] <archief> <doelmap>
    spacezip [OPTIES] --here <archief>
    spacezip [OPTIES] --to-folder <archief>
    spacezip install [--yes] [--dir <map>] [--no-path] [--no-context-menu]
    spacezip uninstall [--yes] [--dir <map>]
    spacezip install-context-menu [--dry-run]
    spacezip uninstall-context-menu

OPTIES:
        --consume     Geef het verwerkte deel van het archief tijdens het uitpakken vrij
                      (hole punching op NTFS of Linux) en verwijder het archief aan het eind.
                      Piekgebruik is dan ongeveer max(archief, uitvoer) in plaats van de som.
                      Het archief is daarna weg: gebruik dit alleen als je het niet meer nodig hebt.
    -y, --yes         Vraag geen bevestiging voor --consume (vereist zonder terminal).
        --overwrite   Overschrijf bestaande bestanden in de doelmap.
        --allow-solid Sta --consume toe op een solid archief (solid RAR of 7z) of een
                      gecomprimeerde stream (tar.gz, tar.xz, tar.zst, tar.bz2, los .gz/.xz).
                      Gaat er halverwege iets mis, dan is de rest daar niet meer uit te halen.
    -q, --quiet       Geen voortgang, alleen de samenvatting en fouten.
        --here        Pak uit in de map waar het archief staat (geen doelmap opgeven).
        --to-folder   Pak uit naar een nieuwe map naast het archief, met de naam van het archief.
        --pause       Wacht aan het eind op Enter (zodat een consolevenster open blijft).
        --popup       Toon de voortgang in een venster in plaats van de console (Windows; het
                      contextmenu gebruikt dit). Met --consume vraagt het venster om bevestiging.
    -h, --help        Toon deze hulp.
    -V, --version     Toon de versie.

FORMATEN:
    zip (ook zip64), RAR 1.3 tot en met 7, 7z, tar, tar.gz, tar.xz, tar.zst, tar.bz2 en
    losse .gz-, .xz-, .zst- en .bz2-bestanden. Herkend aan de inhoud, niet aan de extensie.
    Gesplitste sets (naam.001, naam.002, ...) leest spacezip als een geheel; geef het
    .001-bestand op. Met --consume verdwijnt elk deel zodra het verwerkt is, net als
    bij meerdelige RAR-archieven (.part1.rar, .r00). Een meerdelig RAR-archief kan na
    een afbreking niet halverwege verder, dus dat vraagt om --allow-solid.
    RAR 1.3/1.4 werkt niet met --consume.
    Bij gecomprimeerde streams en solid archieven geeft --consume het archief vrij tot
    waar de decoder heeft gelezen, ook midden in een groot bestand. Daarom vragen die
    om --allow-solid. Bij zip, tar, niet-solid RAR en niet-solid 7z kun je na een
    afbreking de rest redden door opnieuw uit te pakken naar dezelfde map.

GEDRAG:
    Versleutelde entries, symbolische links, onveilige paden en dubbele namen worden
    overgeslagen met een melding. Bestaande bestanden worden zonder --overwrite niet
    aangeraakt. Met --consume weigert spacezip te starten als ook maar een entry zou
    worden overgeslagen, omdat die data anders verloren gaat. Het archief wordt alleen
    verwijderd als alles zonder fouten is uitgepakt.

INSTALLEREN (WINDOWS):
    Setup.exe is dezelfde exe onder een andere naam. Dubbelklikken op een exe met \"setup\"
    in de naam start de installatie, met per stap een vraag. Dat is hetzelfde als
    spacezip install. Het programma komt in %LOCALAPPDATA%\\Programs\\SpaceZip (of --dir),
    optioneel in je PATH en in het rechtermuisklikmenu, en staat daarna in
    \"Apps en onderdelen\". Alleen voor de huidige gebruiker, geen admin nodig.
    spacezip uninstall verwijdert alles weer (ook via \"Apps en onderdelen\").
    --yes slaat de vragen over. SPACEZIP_REGISTRY_PREFIX verplaatst alle registersleutels
    naar een testsleutel onder HKCU (voor tests).

CONTEXTMENU (WINDOWS):
    install-context-menu zet drie opties in het rechtermuisklikmenu van .zip- en .rar-bestanden:
    \"Hier uitpakken\", \"Uitpakken naar map\" en \"Uitpakken en archief verwijderen\" (vraagt
    altijd om bevestiging). Alleen voor de huidige gebruiker (HKCU), geen admin nodig.
    --dry-run toont wat er geschreven zou worden zonder iets te wijzigen.
    uninstall-context-menu haalt alleen deze opties weer weg.
    De omgevingsvariabele SPACEZIP_REGISTRY_ROOT vervangt Software\\Classes (voor tests).

EXITCODES:
    0  alles uitgepakt
    1  klaar, maar een of meer entries zijn overgeslagen of mislukt
    2  verkeerd gebruik (onbekende optie, ontbrekend argument, geen bevestiging)
    3  fout voordat er iets is gewijzigd (archief onleesbaar, --consume geweigerd)
    4  --consume is halverwege gestopt: het archief is deels vrijgegeven

VOORBEELD:
    spacezip groot.zip .\\uit
    spacezip --consume --yes kopie.zip .\\uit
";

struct Args {
    archive: PathBuf,
    dest: PathBuf,
    consume: bool,
    yes: bool,
    overwrite: bool,
    quiet: bool,
    pause: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    popup: bool,
    allow_solid: bool,
}

enum Parsed {
    Run(Args),
    InstallMenu { dry_run: bool },
    UninstallMenu,
    Install(SetupArgs),
    Uninstall(SetupArgs),
    Exit(u8),
}

/// Options for `install` and `uninstall`.
#[derive(Default)]
struct SetupArgs {
    yes: bool,
    dir: Option<PathBuf>,
    no_path: bool,
    no_context_menu: bool,
    /// Show the window instead of asking in the console.
    gui: bool,
}

fn parse_setup_args(cmd: &str, rest: Vec<String>, install: bool) -> Result<SetupArgs, String> {
    let mut a = SetupArgs::default();
    let mut it = rest.into_iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "-y" | "--yes" => a.yes = true,
            "--dir" => {
                a.dir = Some(PathBuf::from(it.next().ok_or("--dir verwacht een map")?));
            }
            "--no-path" if install => a.no_path = true,
            "--no-context-menu" if install => a.no_context_menu = true,
            "--gui" => a.gui = true,
            other => return Err(format!("onbekend argument voor {cmd}: {other}")),
        }
    }
    Ok(a)
}

fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut raw = raw.into_iter().peekable();
    match raw.peek().map(String::as_str) {
        Some("install") => {
            raw.next();
            return parse_setup_args("install", raw.collect(), true).map(Parsed::Install);
        }
        Some("uninstall") => {
            raw.next();
            return parse_setup_args("uninstall", raw.collect(), false).map(Parsed::Uninstall);
        }
        Some("install-context-menu") => {
            raw.next();
            let rest: Vec<String> = raw.collect();
            return match rest.as_slice() {
                [] => Ok(Parsed::InstallMenu { dry_run: false }),
                [d] if d == "--dry-run" => Ok(Parsed::InstallMenu { dry_run: true }),
                _ => Err(format!("onbekende argumenten voor install-context-menu: {}", rest.join(" "))),
            };
        }
        Some("uninstall-context-menu") => {
            raw.next();
            let rest: Vec<String> = raw.collect();
            return if rest.is_empty() {
                Ok(Parsed::UninstallMenu)
            } else {
                Err(format!("onbekende argumenten voor uninstall-context-menu: {}", rest.join(" ")))
            };
        }
        _ => {}
    }

    let mut positional = Vec::new();
    let (mut consume, mut yes, mut overwrite, mut quiet) = (false, false, false, false);
    let (mut here, mut to_folder, mut pause, mut popup) = (false, false, false, false);
    let mut allow_solid = false;
    let mut only_positional = false;
    for a in raw {
        if only_positional || !a.starts_with('-') || a == "-" {
            positional.push(a);
            continue;
        }
        match a.as_str() {
            "--" => only_positional = true,
            "--consume" => consume = true,
            "-y" | "--yes" => yes = true,
            "--overwrite" => overwrite = true,
            "-q" | "--quiet" => quiet = true,
            "--here" => here = true,
            "--to-folder" => to_folder = true,
            "--pause" => pause = true,
            "--popup" => popup = true,
            "--allow-solid" => allow_solid = true,
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(Parsed::Exit(EXIT_OK));
            }
            "-V" | "--version" => {
                println!("spacezip {}", env!("CARGO_PKG_VERSION"));
                return Ok(Parsed::Exit(EXIT_OK));
            }
            other => return Err(format!("onbekende optie: {other}")),
        }
    }
    let (archive, dest) = if here || to_folder {
        if here && to_folder {
            return Err("--here en --to-folder gaan niet samen".into());
        }
        if positional.len() != 1 {
            return Err(format!(
                "met --here of --to-folder verwacht ik alleen het archief, kreeg {} argumenten",
                positional.len()
            ));
        }
        let archive = PathBuf::from(positional.pop().unwrap());
        let parent = match archive.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let dest = if here {
            parent
        } else {
            let name = spacezip::folder_name(&archive)
                .ok_or_else(|| format!("kan geen mapnaam afleiden uit '{}'", archive.display()))?;
            parent.join(name)
        };
        (archive, dest)
    } else {
        if positional.len() != 2 {
            return Err(format!(
                "verwacht precies twee argumenten (archief en doelmap), kreeg er {}",
                positional.len()
            ));
        }
        let dest = PathBuf::from(positional.pop().unwrap());
        (PathBuf::from(positional.pop().unwrap()), dest)
    };
    Ok(Parsed::Run(Args {
        archive,
        dest,
        consume,
        yes,
        overwrite,
        quiet,
        pause,
        popup,
        allow_solid,
    }))
}

fn context_menu(install: bool, dry_run: bool) -> u8 {
    use spacezip::context_menu as cm;
    let root = match cm::root_from_env() {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("fout: {msg}");
            return EXIT_USAGE;
        }
    };
    if install {
        let exe = match std::env::current_exe() {
            Ok(p) => p.display().to_string(),
            Err(e) => {
                eprintln!("fout: kan het pad van spacezip niet bepalen: {e}");
                return EXIT_FATAL;
            }
        };
        if dry_run {
            for kv in cm::plan(&root, &exe) {
                println!("HKCU\\{}", kv.key);
                for (n, v) in kv.values {
                    println!("    {} = {}", if n.is_empty() { "(standaard)" } else { &n }, v);
                }
            }
            println!("(dry run: er is niets gewijzigd)");
            return EXIT_OK;
        }
        match cm::install(&root, &exe) {
            Ok(_) => {
                println!("contextmenu geinstalleerd onder HKCU\\{}", cm::shell_key(&root));
                println!("verwijderen kan met: spacezip uninstall-context-menu");
                EXIT_OK
            }
            Err(e) => {
                eprintln!("fout: {e}");
                EXIT_FATAL
            }
        }
    } else {
        match cm::uninstall(&root) {
            Ok(0) => {
                println!("er stonden geen SpaceZip-opties in het contextmenu");
                EXIT_OK
            }
            Ok(n) => {
                println!("{n} SpaceZip-optie(s) verwijderd uit HKCU\\{}", cm::shell_key(&root));
                EXIT_OK
            }
            Err(e) => {
                eprintln!("fout: {e}");
                EXIT_FATAL
            }
        }
    }
}

fn wait_for_enter() {
    if io::stdin().is_terminal() {
        eprint!("Druk op Enter om dit venster te sluiten.");
        io::stderr().flush().ok();
        let mut s = String::new();
        let _ = io::stdin().read_line(&mut s);
    }
}

fn confirm_consume(args: &Args) -> Result<bool, String> {
    if args.yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() {
        return Err("--consume verwijdert het archief; geef --yes mee als er geen terminal is om te bevestigen".into());
    }
    eprint!(
        "--consume geeft '{}' tijdens het uitpakken vrij en verwijdert het daarna.\n\
         Bij een fout halverwege is het archief deels kwijt. Typ 'ja' om door te gaan: ",
        args.archive.display()
    );
    io::stderr().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "ja" | "j" | "yes" | "y"))
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max - 1).collect::<String>() + "~"
    }
}

/// Asks a yes/no question on the console. Enter alone means `default`.
fn ask(question: &str, default: bool) -> Result<bool, String> {
    eprint!("{question} {} ", if default { "[J/n]" } else { "[j/N]" });
    io::stderr().flush().ok();
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(match line.trim().to_lowercase().as_str() {
        "" => default,
        "j" | "ja" | "y" | "yes" => true,
        _ => false,
    })
}

fn require_terminal(a: &SetupArgs, what: &str) -> Result<(), String> {
    if a.yes || io::stdin().is_terminal() {
        Ok(())
    } else {
        Err(format!("{what} stelt vragen; geef --yes mee als er geen terminal is"))
    }
}

/// The installer or uninstaller window. Falls back to the console when the
/// window cannot be shown.
#[cfg(windows)]
fn run_setup_window(mode: spacezip::setup_ui::Mode, dir: Option<PathBuf>, a: SetupArgs) -> u8 {
    unsafe {
        let _ = windows::Win32::System::Console::FreeConsole();
    }
    match spacezip::setup_ui::run(mode, dir) {
        Ok(true) => EXIT_OK,
        Ok(false) => EXIT_USAGE,
        Err(_) => {
            unsafe {
                let _ = windows::Win32::System::Console::AllocConsole();
            }
            let a = SetupArgs { gui: false, ..a };
            match mode {
                spacezip::setup_ui::Mode::Install => setup_install(a),
                spacezip::setup_ui::Mode::Uninstall => setup_uninstall(a),
            }
        }
    }
}

fn setup_install(a: SetupArgs) -> u8 {
    use spacezip::install::{self, Choices, Layout, ModernMenu};
    #[cfg(windows)]
    if a.gui {
        let dir = a.dir.clone();
        return run_setup_window(spacezip::setup_ui::Mode::Install, dir, a);
    }
    if let Err(msg) = require_terminal(&a, "install") {
        eprintln!("fout: {msg}");
        return EXIT_USAGE;
    }
    let layout = match Layout::from_env(a.dir) {
        Ok(l) => l,
        Err(msg) => {
            eprintln!("fout: {msg}");
            return EXIT_USAGE;
        }
    };
    let source = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fout: kan het pad van dit programma niet bepalen: {e}");
            return EXIT_FATAL;
        }
    };
    println!("SpaceZip {} installeren", env!("CARGO_PKG_VERSION"));
    println!("Alleen voor jouw account, er zijn geen beheerdersrechten nodig.");
    println!();
    let step = |q: &str| -> Result<bool, String> { if a.yes { Ok(true) } else { ask(q, true) } };
    let result = (|| -> Result<Option<Choices>, String> {
        if !step(&format!("Installeren in {} ?", layout.install_dir.display()))? {
            return Ok(None);
        }
        let path = !a.no_path && step("Map toevoegen aan je PATH, zodat 'spacezip' in elke terminal werkt?")?;
        let context_menu = !a.no_context_menu
            && step("Opties toevoegen aan het rechtermuisklikmenu van .zip- en .rar-bestanden?")?;
        Ok(Some(Choices { path, context_menu }))
    })();
    let choices = match result {
        Ok(Some(c)) => c,
        Ok(None) => {
            println!("Afgebroken, er is niets gewijzigd.");
            return EXIT_OK;
        }
        Err(msg) => {
            eprintln!("fout: {msg}");
            return EXIT_USAGE;
        }
    };
    if choices.context_menu && layout.package && spacezip::package::available() {
        #[cfg(windows)]
        if !spacezip::package::cert_trusted() {
            println!("Voor het hoofdmenu van Windows 11 moet Windows het SpaceZip-certificaat eenmalig vertrouwen.");
            println!("Windows vraagt daarvoor nu om toestemming (UAC).");
        }
    }
    match install::install(&layout, &source, choices) {
        Ok(done) => {
            println!();
            println!("Geinstalleerd: {}", layout.exe().display());
            if choices.path {
                println!("PATH bijgewerkt. Open een nieuw terminalvenster om 'spacezip' te gebruiken.");
            }
            match done.modern_menu {
                ModernMenu::NotChosen => {}
                ModernMenu::Registered => {
                    println!("Rechtermuisklikmenu toegevoegd, in Windows 11 direct in het menu onder 'SpaceZip'.");
                    println!("Zie je het nog niet? Herstart Verkenner of meld je af en weer aan.");
                }
                ModernMenu::NotInBuild | ModernMenu::FilesOnly => {
                    println!("Rechtermuisklikmenu toegevoegd (Windows 11: onder 'Meer opties weergeven').");
                }
                ModernMenu::Declined => {
                    println!("Rechtermuisklikmenu toegevoegd (Windows 11: onder 'Meer opties weergeven').");
                    println!("Voor het hoofdmenu van Windows 11 is toestemming nodig; installeer opnieuw om het alsnog te doen.");
                }
                ModernMenu::Failed(e) => {
                    println!("Rechtermuisklikmenu toegevoegd (Windows 11: onder 'Meer opties weergeven').");
                    println!("Het item in het hoofdmenu van Windows 11 lukte niet: {e}");
                }
            }
            println!("Verwijderen kan via 'Apps en onderdelen' of met: spacezip uninstall");
            EXIT_OK
        }
        Err(e) => {
            eprintln!();
            eprintln!("fout: {e}");
            eprintln!("SpaceZip is niet (volledig) geinstalleerd. Opnieuw proberen kan veilig.");
            EXIT_FATAL
        }
    }
}

fn setup_uninstall(a: SetupArgs) -> u8 {
    use spacezip::install::{self, Layout};
    #[cfg(windows)]
    if a.gui {
        let running = std::env::current_exe().unwrap_or_default();
        let dir = a.dir.clone().or_else(|| {
            Layout::from_env(None)
                .ok()
                .and_then(|l| install::registered_dir(&l).ok().flatten())
                .or_else(|| running.parent().map(|p| p.to_path_buf()))
        });
        return run_setup_window(spacezip::setup_ui::Mode::Uninstall, dir, a);
    }
    if let Err(msg) = require_terminal(&a, "uninstall") {
        eprintln!("fout: {msg}");
        return EXIT_USAGE;
    }
    let running = std::env::current_exe().unwrap_or_default();
    // Which folder: --dir, else the registered one, else where this exe lives.
    let dir = a.dir.clone().or_else(|| {
        Layout::from_env(None)
            .ok()
            .and_then(|l| install::registered_dir(&l).ok().flatten())
            .or_else(|| running.parent().map(|p| p.to_path_buf()))
    });
    let layout = match Layout::from_env(dir) {
        Ok(l) => l,
        Err(msg) => {
            eprintln!("fout: {msg}");
            return EXIT_USAGE;
        }
    };
    if !a.yes {
        match ask(&format!("SpaceZip verwijderen uit {} ?", layout.install_dir.display()), false) {
            Ok(true) => {}
            Ok(false) => {
                println!("Afgebroken, er is niets gewijzigd.");
                return EXIT_OK;
            }
            Err(msg) => {
                eprintln!("fout: {msg}");
                return EXIT_USAGE;
            }
        }
    }
    match install::uninstall(&layout, &running) {
        Ok(r) => {
            println!("Rechtermuisklikmenu: {} optie(s) verwijderd", r.menu_entries);
            println!("PATH: {}", if r.path_entry { "map verwijderd" } else { "stond er niet in" });
            println!("Apps en onderdelen: {}", if r.registration { "verwijderd" } else { "stond er niet in" });
            if r.package {
                println!("Windows 11-menupakket: verwijderd");
            }
            if r.exe_deleted_later {
                println!("spacezip.exe wordt over enkele seconden verwijderd.");
            } else if r.exe_deleted {
                println!("spacezip.exe verwijderd.");
            }
            println!("SpaceZip is verwijderd.");
            EXIT_OK
        }
        Err(e) => {
            eprintln!("fout: {e}");
            EXIT_FATAL
        }
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // Setup.exe is this same program: double-clicked without arguments, it installs.
    let setup_name = std::env::current_exe().is_ok_and(|p| spacezip::install::is_setup_name(&p));
    let setup_mode = raw.is_empty() && setup_name;
    // Setup.exe is a window program and gets no console of its own. Started
    // with arguments from a terminal, it writes to that terminal.
    #[cfg(windows)]
    if setup_name && !raw.is_empty() {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    let popup_requested = cfg!(windows) && raw.iter().any(|a| a == "--popup");
    let pause_requested = !popup_requested && ((setup_mode && !cfg!(windows)) || raw.iter().any(|a| a == "--pause"));
    // Setup.exe shows its window; a console only where that cannot work.
    let parsed = if setup_mode {
        Ok(Parsed::Install(SetupArgs { gui: cfg!(windows), ..SetupArgs::default() }))
    } else {
        parse_args(raw)
    };
    let code = match parsed {
        Ok(Parsed::Run(a)) => run(a),
        Ok(Parsed::Install(a)) => setup_install(a),
        Ok(Parsed::Uninstall(a)) => {
            // Started from "Apps en onderdelen" there is a fresh console: keep it open.
            let interactive = !a.yes && !a.gui;
            let c = setup_uninstall(a);
            if interactive {
                wait_for_enter();
            }
            c
        }
        Ok(Parsed::InstallMenu { dry_run }) => context_menu(true, dry_run),
        Ok(Parsed::UninstallMenu) => context_menu(false, false),
        Ok(Parsed::Exit(code)) => code,
        Err(msg) => {
            if popup_requested {
                popup_message(&format!("SpaceZip kan niet starten: {msg}"));
            }
            eprintln!("fout: {msg}");
            eprintln!("gebruik: spacezip [OPTIES] <archief> <doelmap>   (zie --help)");
            EXIT_USAGE
        }
    };
    if pause_requested {
        wait_for_enter();
    }
    ExitCode::from(code)
}

/// A plain message box, for errors in popup mode before the window exists.
#[cfg(windows)]
fn popup_message(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
    use windows::core::{HSTRING, w};
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("SpaceZip"), MB_OK | MB_ICONWARNING) };
}

#[cfg(not(windows))]
fn popup_message(_text: &str) {}

/// Runs in the popup window (Windows). The console window, if Explorer made
/// one, is let go first, so only the popup is visible.
#[cfg(windows)]
fn run_popup(args: Args) -> u8 {
    use spacezip::popup::{Job, run};
    unsafe {
        let _ = windows::Win32::System::Console::FreeConsole();
    }
    let job = Job {
        archive: args.archive,
        dest: args.dest,
        opts: Options { consume: args.consume, overwrite: args.overwrite, allow_solid: args.allow_solid },
        confirm: args.consume && !args.yes,
    };
    match run(job) {
        Ok(None) => EXIT_USAGE,
        Ok(Some(Ok(report))) => if report.problems.is_empty() { EXIT_OK } else { EXIT_PROBLEMS },
        Ok(Some(Err(Error::ConsumeAborted { .. }))) => EXIT_PARTLY_CONSUMED,
        Ok(Some(Err(_))) => EXIT_FATAL,
        Err(e) => {
            popup_message(&format!("SpaceZip kon het venster niet openen: {e}"));
            EXIT_FATAL
        }
    }
}

fn run(args: Args) -> u8 {
    let _ = args.pause; // handled in main, also for usage errors
    #[cfg(windows)]
    if args.popup {
        return run_popup(args);
    }
    if args.consume {
        match confirm_consume(&args) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("afgebroken, er is niets gewijzigd");
                return EXIT_USAGE;
            }
            Err(msg) => {
                eprintln!("fout: {msg}");
                return EXIT_USAGE;
            }
        }
    }

    let opts = Options {
        consume: args.consume,
        overwrite: args.overwrite,
        allow_solid: args.allow_solid,
    };
    let live = io::stderr().is_terminal();
    let quiet = args.quiet;
    let on_progress = |p: &Progress| {
        if quiet {
            return;
        }
        let pct = if p.total_bytes > 0 {
            p.written as f64 * 100.0 / p.total_bytes as f64
        } else {
            100.0
        };
        let line = format!(
            "[{}/{}] {:>5.1}%  {} van {}  archief op schijf: {}  {}",
            p.done,
            p.total,
            pct,
            human(p.written),
            human(p.total_bytes),
            human(p.archive_allocated),
            truncate(p.name, 40)
        );
        if live {
            eprint!("\r\x1b[2K{line}");
            if p.done == p.total {
                eprintln!();
            }
        } else {
            eprintln!("{line}");
        }
    };

    match extract(&args.archive, &args.dest, &opts, on_progress) {
        Ok(report) => {
            for p in &report.problems {
                eprintln!("waarschuwing: {p}");
            }
            println!(
                "{} bestand(en) en {} map(pen) uitgepakt naar {}",
                report.files,
                report.dirs,
                args.dest.display()
            );
            println!("archief (logisch) : {:>15} bytes  ({})", report.archive_len, human(report.archive_len));
            println!("uitgepakt         : {:>15} bytes  ({})", report.written, human(report.written));
            println!("normaal piek (A+B): {:>15} bytes  ({})", report.naive_peak(), human(report.naive_peak()));
            println!("gemeten piek      : {:>15} bytes  ({})", report.peak, human(report.peak));
            if report.resumed > 0 {
                println!(
                    "verder gegaan na een onderbroken run: {} entr{} waren al uitgepakt",
                    report.resumed,
                    if report.resumed == 1 { "y" } else { "ies" }
                );
            }
            if report.archive_deleted {
                println!("archief verwijderd (leeg na consumeren)");
            }
            if report.problems.is_empty() {
                EXIT_OK
            } else {
                eprintln!("{} entr{} overgeslagen of mislukt", report.problems.len(),
                    if report.problems.len() == 1 { "y" } else { "ies" });
                EXIT_PROBLEMS
            }
        }
        Err(e) => {
            if live && !quiet {
                eprintln!();
            }
            eprintln!("fout: {e}");
            match e {
                Error::Fatal(_) | Error::Refused(_) => EXIT_FATAL,
                Error::ConsumeAborted { .. } => EXIT_PARTLY_CONSUMED,
            }
        }
    }
}
