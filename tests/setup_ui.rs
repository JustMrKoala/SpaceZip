//! Draws every stage of the installer window into PNG files
//! (target/setup-snapshots), to look at when the design changes.

#![cfg(windows)]

use std::path::Path;

use spacezip::setup_ui::{Mode, Screen, Stage, snapshot};

fn shoot(name: &str, s: &Screen) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("setup-snapshots");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.png"));
    let _ = std::fs::remove_file(&path);
    snapshot(s, 3.0, &path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 20_000, "{name}.png is (bijna) leeg");
}

#[test]
fn every_stage_draws() {
    let base = Screen {
        mode: Mode::Install,
        stage: Stage::Choose,
        dir: r"C:\Users\naam\AppData\Local\Programs\SpaceZip".into(),
        version: "0.1.0",
        context_menu: true,
        path: false,
        needs_uac: true,
    };
    shoot("1-kiezen", &base);
    shoot("2-bezig", &Screen { stage: Stage::Working, ..base.clone() });
    shoot(
        "3-klaar",
        &Screen {
            stage: Stage::Done(vec![
                (r"Geïnstalleerd in C:\Users\naam\AppData\Local\Programs\SpaceZip".into(), false),
                ("Rechtermuisklik op een archief en kies SpaceZip.".into(), false),
            ]),
            ..base.clone()
        },
    );
    shoot("4-mislukt", &Screen { stage: Stage::Failed("kan spacezip.exe niet schrijven: toegang geweigerd. Opnieuw proberen kan veilig.".into()), ..base.clone() });
    shoot("5-verwijderen", &Screen { mode: Mode::Uninstall, ..base.clone() });
    shoot("6-verwijderd", &Screen { mode: Mode::Uninstall, stage: Stage::Done(vec![("SpaceZip is van deze computer gehaald.".into(), false)]), ..base });
}
