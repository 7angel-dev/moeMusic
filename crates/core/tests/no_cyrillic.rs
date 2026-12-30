use std::fs;
use std::path::{Path, PathBuf};

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to read directory {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("failed to read dir entry: {err}"));
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_cyrillic_outside_i18n_rs() {
    let core_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = core_dir
        .parent()
        .and_then(Path::parent)
        .expect("crates/core must live under <workspace>/crates/core");
    let crates_dir = workspace_root.join("crates");
    let allowed_i18n = core_dir
        .join("src")
        .join("i18n.rs")
        .canonicalize()
        .expect("crates/core/src/i18n.rs must exist");

    let mut files = Vec::new();
    collect_rs_files(&crates_dir, &mut files);
    files.sort();

    assert!(
        !files.is_empty(),
        "expected at least one .rs file under {}",
        crates_dir.display()
    );

    for file in files {
        let canonical = file
            .canonicalize()
            .unwrap_or_else(|err| panic!("failed to canonicalize {}: {err}", file.display()));
        if canonical == allowed_i18n {
            continue;
        }

        let content = fs::read_to_string(&file)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", file.display()));
        for (line_idx, line) in content.lines().enumerate() {
            if let Some(ch) = line.chars().find(|c| ('\u{0400}'..='\u{04FF}').contains(c)) {
                panic!(
                    "Cyrillic character U+{:04X} found outside crates/core/src/i18n.rs at {}:{}",
                    ch as u32,
                    file.display(),
                    line_idx + 1
                );
            }
        }
    }
}
