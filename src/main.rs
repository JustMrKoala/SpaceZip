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
spacezip: pak een zip-archief uit, optioneel terwijl het archief van schijf verdwijnt

GEBRUIK:
    spacezip [OPTIES] <archief.zip> <doelmap>
    spacezip [OPTIES] --here <archief.zip>
    spacezip [OPTIES] --to-folder <archief.zip>
    spacezip install-context-menu [--dry-run]
    spacezip uninstall-context-menu

OPTIES:
        --consume     Geef het verwerkte deel van het archief tijdens het uitpakken vrij
                      (hole punching op NTFS of Linux) en verwijder het archief aan het eind.
                      Piekgebruik is dan ongeveer max(archief, uitvoer) in plaats van de som.
                      Het archief is daarna weg: gebruik dit alleen als je het niet meer nodig hebt.
    -y, --yes         Vraag geen bevestiging voor --consume (vereist zonder terminal).
        --overwrite   Overschrijf bestaande bestanden in de doelmap.
    -q, --quiet       Geen voortgang, alleen de samenvatting en fouten.
        --here        Pak uit in de map waar het archief staat (geen doelmap opgeven).
        --to-folder   Pak uit naar een nieuwe map naast het archief, met de naam van het archief.
        --pause       Wacht aan het eind op Enter (voor het contextmenu, zodat het venster open blijft).
    -h, --help        Toon deze hulp.
    -V, --version     Toon de versie.

GEDRAG:
    Versleutelde entries, symbolische links, onveilige paden en dubbele namen worden
    overgeslagen met een melding. Bestaande bestanden worden zonder --overwrite niet
    aangeraakt. Met --consume weigert spacezip te starten als ook maar een entry zou
    worden overgeslagen, omdat die data anders verloren gaat. Het archief wordt alleen
    verwijderd als alles zonder fouten is uitgepakt.

CONTEXTMENU (WINDOWS):
    install-context-menu zet drie opties in het rechtermuisklikmenu van .zip-bestanden:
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
}

enum Parsed {
    Run(Args),
    InstallMenu { dry_run: bool },
    UninstallMenu,
    Exit(u8),
}

fn parse_args(raw: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut raw = raw.into_iter().peekable();
    match raw.peek().map(String::as_str) {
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
    let (mut here, mut to_folder, mut pause) = (false, false, false);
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
            let stem = archive
                .file_stem()
                .ok_or_else(|| format!("kan geen mapnaam afleiden uit '{}'", archive.display()))?;
            parent.join(stem)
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

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let pause_requested = raw.iter().any(|a| a == "--pause");
    let code = match parse_args(raw) {
        Ok(Parsed::Run(a)) => run(a),
        Ok(Parsed::InstallMenu { dry_run }) => context_menu(true, dry_run),
        Ok(Parsed::UninstallMenu) => context_menu(false, false),
        Ok(Parsed::Exit(code)) => code,
        Err(msg) => {
            eprintln!("fout: {msg}");
            eprintln!("gebruik: spacezip [OPTIES] <archief.zip> <doelmap>   (zie --help)");
            EXIT_USAGE
        }
    };
    if pause_requested {
        wait_for_enter();
    }
    ExitCode::from(code)
}

fn run(args: Args) -> u8 {
    let _ = args.pause; // handled in main, also for usage errors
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
