//! `kit img crop A B --sheet --out FILE` writes the sheet at FILE and the crops beside it, so a
//! FILE that names an input must exit 2 before anything is written, leaving the input as it was.

use std::process::Command;

#[test]
fn sheet_out_naming_an_input_overwrites_nothing() {
    let dir = std::env::temp_dir().join(format!("kit-crop-sheet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbImage::from_pixel(40, 30, image::Rgb([200, 10, 10]))
            .save(dir.join(name))
            .unwrap();
    }
    let before = std::fs::read(dir.join("b.png")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kit"))
        .args(["img", "crop", "a.png", "b.png", "--box", "0,0,10,10", "--sheet", "--out", "b.png"])
        .env("XDG_STATE_HOME", dir.join("state"))
        .current_dir(&dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("the sheet would replace it"), "{stderr}");
    assert_eq!(std::fs::read(dir.join("b.png")).unwrap(), before);
    assert!(!dir.join("a-crop.png").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
