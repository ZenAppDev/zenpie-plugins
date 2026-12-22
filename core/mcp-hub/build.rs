use std::env;
use std::fs;
use std::path::Path;

fn minify_json(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    for &b in input {
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
            out.push(b);
        } else if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            out.push(b);
        }
    }
    out
}

fn main() {
    let src = Path::new("../../catalogs/mcp-curated.json");
    println!("cargo:rerun-if-changed={}", src.display());
    let raw = fs::read(src).expect("read catalogs/mcp-curated.json");
    let min = minify_json(&raw);
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let dst = Path::new(&out_dir).join("mcp-curated.min.json");
    fs::write(&dst, min).expect("write mcp-curated.min.json");
}
