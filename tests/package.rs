//! Keeps the Windows 11 menu pieces in step: the packed .msix must hold the
//! current manifest, and the manifest, the DLL and the installer must agree on
//! the class id, the file types and the package identity.

use std::io::Read;
use std::path::Path;

/// The project folder; SPACEZIP_TEST_ROOT replaces it when the tests run
/// elsewhere than they were built (Linux tests in WSL).
fn root() -> std::path::PathBuf {
    std::env::var_os("SPACEZIP_TEST_ROOT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf())
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap()
}

#[test]
fn msix_holds_current_manifest() {
    let f = std::fs::File::open(root().join("installer/sparse/SpaceZip.msix")).unwrap();
    let mut z = zip::ZipArchive::new(f).unwrap();
    let mut packed = String::new();
    z.by_name("AppxManifest.xml").unwrap().read_to_string(&mut packed).unwrap();
    assert_eq!(
        packed,
        read("installer/sparse/content/AppxManifest.xml"),
        "installer/sparse/SpaceZip.msix is verouderd: draai installer/make-msix.ps1"
    );
    assert!(z.by_name("Assets/logo.png").is_ok() || z.by_name("Assets\\logo.png").is_ok());
    // Windows only installs it signed (installer/make-msix.ps1 does that).
    assert!(z.by_name("AppxSignature.p7x").is_ok(), "SpaceZip.msix is niet ondertekend");
    let thumb = read("installer/sparse/SpaceZip.thumbprint");
    assert!(thumb.len() == 40 && thumb.chars().all(|c| c.is_ascii_hexdigit()), "{thumb}");
    assert!(std::fs::metadata(root().join("installer/sparse/SpaceZip.cer")).unwrap().len() > 100);
}

#[test]
fn manifest_dll_and_installer_agree() {
    let manifest = read("installer/sparse/content/AppxManifest.xml");
    let dll = read("shell/src/lib.rs");
    // The CLSID as the DLL writes it: GUID::from_u128(0x5FDE8DA1_7D9C_...).
    let start = dll.find("GUID::from_u128(0x").unwrap() + "GUID::from_u128(0x".len();
    let hex: String = dll[start..start + 36].to_string();
    let clsid = hex.replace('_', "-");
    let expect = spacezip::context_menu::EXTENSIONS.len() + 1;
    assert_eq!(manifest.matches(&clsid).count(), expect, "CLSID {clsid} hoort {expect} keer in het manifest");

    for ext in spacezip::context_menu::EXTENSIONS {
        assert!(manifest.contains(&format!(r#"<desktop5:ItemType Type="{ext}">"#)), "manifest mist {ext}");
        let bare = ext.trim_start_matches('.');
        assert!(dll.contains(&format!("\"{bare}\"")), "DLL mist {ext}");
    }
    assert!(manifest.contains(&format!(r#"Name="{}""#, spacezip::package::PACKAGE_NAME)));
    assert!(manifest.contains(&format!(r#"Publisher="{}""#, spacezip::package::PACKAGE_PUBLISHER)));
    assert!(manifest.contains(&format!(r#"Path="{}""#, spacezip::package::DLL_NAME)));
}
