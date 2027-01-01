//! The files a package must carry or it is broken. A missing model used to be a printed note and the build went on
//! (the Linux AppImage of 2026-11-28 shipped without the EdgeTAM models); now a missing or truncated file fails the package.
//! `cargo xtask check-package <folder>` runs the same check on any extracted package (AppDir, `.app/Contents/Resources`).

use std::path::{Path, PathBuf};

/// The EdgeTAM ONNX parts of Magic Mask: file name and a lower bound for its size (about 90 % of the export).
pub const SUBJECT_MASK_MODELS: [(&str, u64); 5] = [
    ("edgetam_encoder.onnx", 17_000_000),
    ("edgetam_decoder.onnx", 23_000_000),
    ("edgetam_decoder_box.onnx", 23_000_000),
    ("edgetam_mem_encoder.onnx", 5_900_000),
    ("edgetam_mem_attention.onnx", 29_000_000),
];

/// sha256 per part (`packaging/edgetam-models.sha256`, the same file scripts/fetch-models.sh checks).
const PINS: &str = include_str!("../../../packaging/edgetam-models.sha256");

/// The pinned hash of `name`, if any.
fn pin(name: &str) -> Option<&'static str> {
    PINS.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
        let (sha, file) = l.split_once("  ")?;
        (file.trim() == name).then_some(sha)
    })
}

/// Files of `dir` whose sha256 differs from the pin (a file that is missing is `problems`' business).
pub fn wrong_hashes(dir: &Path) -> Vec<String> {
    SUBJECT_MASK_MODELS
        .iter()
        .filter(|(name, _)| dir.join(name).exists())
        .filter_map(|(name, _)| {
            let got = crate::onnxruntime::sha256(&dir.join(name)).unwrap_or_default();
            (pin(name) != Some(got.as_str())).then(|| format!("{name}: sha256 {got} is not the pinned one"))
        })
        .collect()
}

/// What is wrong in `dir` against `required`: one line per missing file or file under its size bound. Empty = fine.
pub fn problems(dir: &Path, required: &[(&str, u64)]) -> Vec<String> {
    required
        .iter()
        .filter_map(|(name, min)| match std::fs::metadata(dir.join(name)) {
            Err(_) => Some(format!("{name}: missing")),
            Ok(m) if m.len() < *min => Some(format!("{name}: {} bytes, expected at least {min}", m.len())),
            Ok(_) => None,
        })
        .collect()
}

/// Fails with every problem, naming the folder.
pub fn require(what: &str, dir: &Path, required: &[(&str, u64)]) -> Result<(), String> {
    let bad = problems(dir, required);
    if bad.is_empty() { Ok(()) } else { Err(format!("{what} incomplete in {}: {}", dir.display(), bad.join("; "))) }
}

/// Copies the EdgeTAM parts from `models` into `dest`, after checking the source. `SQ_ALLOW_NO_MODELS=1` skips the
/// bundle with a warning (a deliberate build without Magic Mask); anything else that is missing is an error.
pub fn bundle_subject_mask(models: &Path, dest: &Path) -> Result<(), String> {
    let checked =
        require("subject mask models", models, &SUBJECT_MASK_MODELS).and_then(|()| match wrong_hashes(models) {
            w if w.is_empty() => Ok(()),
            w => Err(format!(
                "subject mask models in {} do not match packaging/edgetam-models.sha256: {}",
                models.display(),
                w.join("; ")
            )),
        });
    if let Err(e) = checked {
        if std::env::var_os("SQ_ALLOW_NO_MODELS").is_some_and(|v| v == "1") {
            println!("== WARNING: {e} (SQ_ALLOW_NO_MODELS=1: packaging without Magic Mask models)");
            return Ok(());
        }
        return Err(format!(
            "{e}; set SQ_SUBJECT_MASK_MODELS to the export folder (SQ_ALLOW_NO_MODELS=1 packages without)"
        ));
    }
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for (name, _) in SUBJECT_MASK_MODELS {
        std::fs::copy(models.join(name), dest.join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(())
}

/// `cargo xtask check-package <folder-with-SubjectMask>`: exit status says whether the models are all there.
pub fn run_check(args: &[String]) -> Result<(), String> {
    let root = args.first().map(PathBuf::from).ok_or("usage: cargo xtask check-package <extracted package folder>")?;
    let dir = ["SubjectMask", "usr/bin/SubjectMask", "Contents/Resources/SubjectMask"]
        .iter()
        .map(|p| root.join(p))
        .find(|p| p.is_dir())
        .unwrap_or_else(|| root.join("SubjectMask"));
    require("subject mask models", &dir, &SUBJECT_MASK_MODELS)?;
    println!("package ok: {} EdgeTAM models in {}", SUBJECT_MASK_MODELS.len(), dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sq-xtask-required-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    fn fill(dir: &Path, skip: Option<&str>, short: Option<&str>) {
        for (name, min) in SUBJECT_MASK_MODELS {
            if Some(name) == skip {
                continue;
            }
            let len = if Some(name) == short { 10 } else { min };
            std::fs::write(dir.join(name), vec![0u8; len as usize]).expect("write");
        }
    }

    #[test]
    fn every_model_has_a_pin_and_the_windows_installer_pins_the_same() {
        let ps1 = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packaging/windows/build-installer.ps1"
        ))
        .expect("installer");
        for (name, _) in SUBJECT_MASK_MODELS {
            let sha = pin(name).unwrap_or_else(|| panic!("no pin for {name}"));
            assert_eq!(sha.len(), 64);
            assert!(ps1.contains(sha), "{name}: the installer pins another hash");
        }
    }

    #[test]
    fn a_folder_without_models_fails_and_names_each_file() {
        let dir = scratch("none");
        let bad = problems(&dir, &SUBJECT_MASK_MODELS);
        assert_eq!(bad.len(), 5);
        assert!(require("m", &dir, &SUBJECT_MASK_MODELS).unwrap_err().contains("edgetam_encoder.onnx: missing"));
    }

    #[test]
    fn a_missing_or_truncated_part_fails_a_full_set_passes() {
        let dir = scratch("parts");
        fill(&dir, Some("edgetam_decoder.onnx"), Some("edgetam_encoder.onnx"));
        let bad = problems(&dir, &SUBJECT_MASK_MODELS);
        assert_eq!(bad.len(), 2, "{bad:?}");
        fill(&dir, None, None);
        assert!(problems(&dir, &SUBJECT_MASK_MODELS).is_empty());
    }

    #[test]
    fn bundling_copies_a_full_set_and_refuses_an_empty_source() {
        let (src, dest) = (scratch("src"), scratch("dest").join("SubjectMask"));
        assert!(bundle_subject_mask(&src, &dest).is_err());
        assert!(!dest.exists());
        fill(&src, None, None);
        let err = bundle_subject_mask(&src, &dest).unwrap_err();
        assert!(err.contains("sha256"), "right size, wrong content must fail: {err}");
        assert!(!dest.exists());
    }
}
