//! Draws every phase of the popup into PNG files (target/popup-snapshots) and
//! checks that something was drawn. The images are meant to be looked at when
//! the design changes.

#![cfg(windows)]

use std::path::{Path, PathBuf};

use spacezip::popup::{Phase, Summary, View, snapshot};

fn out_dir() -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("popup-snapshots");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn base(consume: bool) -> View {
    View {
        archive_name: "Fotos vakantie 2026.zip".into(),
        dest: r"D:\Downloads\Fotos vakantie 2026".into(),
        consume,
        phase: Phase::Running,
        done: 812,
        total: 2022,
        written: 1_610_612_736,
        total_bytes: 4_294_967_296,
        archive_len: 3_328_599_654,
        allocated: 2_040_109_465,
        current: r"DCIM\100CANON\IMG_4711.CR3".into(),
        elapsed: 14.2,
    }
}

fn shoot(name: &str, view: &View) {
    let path = out_dir().join(format!("{name}.png"));
    let _ = std::fs::remove_file(&path);
    snapshot(view, 3.0, &path).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    // A flat image compresses to almost nothing; a drawn one does not.
    assert!(len > 20_000, "{name}.png is maar {len} bytes");
}

#[test]
fn every_phase_draws() {
    shoot("1-bevestigen", &View { phase: Phase::Confirm, done: 0, written: 0, allocated: 3_328_599_654, ..base(true) });
    shoot("2-bezig", &base(false));
    shoot("3-bezig-consume", &base(true));
    let summary = Summary {
        files: 2022,
        written: 4_294_967_296,
        peak: 4_402_341_478,
        naive_peak: 7_623_566_950,
        archive_deleted: true,
        problems: vec![],
        resumed: 0,
    };
    shoot("4-klaar", &View { phase: Phase::Done(summary.clone()), ..base(true) });
    let with_problems = Summary {
        problems: vec!["geheim.txt: versleuteld".into(), "link: symbolische link".into(), "x".into()],
        archive_deleted: false,
        ..summary
    };
    shoot("5-klaar-problemen", &View { phase: Phase::Done(with_problems), ..base(false) });
    shoot(
        "6-fout",
        &View {
            phase: Phase::Failed(
                "fout bij 'map/groot.bin': de schijf is vol. Het archief is vrijgegeven tot 1,2 GB; pak opnieuw uit naar dezelfde map om de rest te redden.".into(),
            ),
            ..base(true)
        },
    );
}
