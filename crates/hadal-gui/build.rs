use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/flags");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let flags_dir = manifest_dir.join("assets").join("flags");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("flags_table.rs");

    let mut codes = Vec::new();
    if let Ok(entries) = fs::read_dir(&flags_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("svg")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && stem.len() == 2
                && stem.chars().all(|c| c.is_ascii_alphabetic())
            {
                codes.push(stem.to_ascii_uppercase());
            }
        }
    }
    codes.sort();
    codes.dedup();

    let mut out = fs::File::create(&out_file).expect("create flags_table.rs");
    writeln!(out, "pub fn flag_svg_bytes(code: &str) -> Option<&'static [u8]> {{").unwrap();
    writeln!(out, "    match code {{").unwrap();
    for code in &codes {
        let abs_path = flags_dir.join(format!("{code}.svg"));
        writeln!(
            out,
            "        \"{code}\" => Some(include_bytes!({:?})),",
            abs_path.to_string_lossy()
        )
        .unwrap();
    }
    writeln!(out, "        _ => None,").unwrap();
    writeln!(out, "    }}").unwrap();
    writeln!(out, "}}").unwrap();
}
