use std::{env, fs, path::Path};

/// Unwraps Svelte's `:global(...)` so the old editor's scoped CSS can be fed to Blitz as plain CSS.
fn unwrap_global(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find(":global(") {
        out.push_str(&rest[..start]);
        let after = &rest[start + ":global(".len()..];
        let mut depth = 1;
        let mut end = after.len();
        for (index, ch) in after.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = index;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push_str(&unwrap_global(&after[..end]));
        rest = &after[(end + 1).min(after.len())..];
    }
    out.push_str(rest);
    out
}

fn style_block(source: &str) -> &str {
    let Some(open) = source.rfind("<style") else {
        return "";
    };
    let body = &source[open..];
    let start = body.find('>').map_or(body.len(), |i| i + 1);
    let end = body.find("</style>").unwrap_or(body.len());
    &body[start..end]
}

/// The icon, the version and the manifest of the program.
fn resources() {
    let out = env::var("OUT_DIR").unwrap();
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let icon = Path::new("../build/windows/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let manifest = Path::new(&out).join("app.manifest");
    fs::write(
        &manifest,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly manifestVersion="1.0" xmlns="urn:schemas-microsoft-com:asm.v1">
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">permonitorv2,permonitor</dpiAwareness>
  </windowsSettings></application>
</assembly>
"#,
    )
    .unwrap();
    let path = |p: &Path| fs::canonicalize(p).unwrap().to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "/");
    let numbers = format!("{},0", version.replace('.', ","));
    let script = format!(
        "1 ICON \"{}\"\n1 24 \"{}\"\n1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\nFILETYPE 1\n\
         BEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904B0\"\nBEGIN\n\
         VALUE \"ProductName\", \"MDNote\"\nVALUE \"FileDescription\", \"MDNote\"\n\
         VALUE \"FileVersion\", \"{version}\"\nVALUE \"ProductVersion\", \"{version}\"\nEND\nEND\n\
         BLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x409, 1200\nEND\nEND\n",
        path(icon),
        path(&manifest)
    );
    let (source, object) = (Path::new(&out).join("app.rc"), Path::new(&out).join("app.res.o"));
    fs::write(&source, script).unwrap();
    let made = std::process::Command::new("x86_64-w64-mingw32-windres").arg(&source).arg("-o").arg(&object).status();
    assert!(made.is_ok_and(|s| s.success()), "windres of llvm-mingw has to be on the PATH");
    println!("cargo:rustc-link-arg-bins={}", object.display());
}

fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    resources();

    // Reuse the current editor's stylesheet so the Blitz view matches the existing look.
    // The old frontend stays as the visual reference until replacement sign-off (see spec).
    let frontend = Path::new("../frontend/src");
    let app_css = frontend.join("app.css");
    let editor = frontend.join("lib/components/Editor.svelte");
    println!("cargo:rerun-if-changed={}", app_css.display());
    println!("cargo:rerun-if-changed={}", editor.display());
    let mut css = fs::read_to_string(&app_css).expect("read frontend/src/app.css");
    css.push('\n');
    let editor = fs::read_to_string(&editor).expect("read Editor.svelte");
    // Task checkboxes are spans in the Blitz DOM (Stylo's servo build leaves `appearance`
    // unimplemented, so a real <input> always paints natively). Point the rules at them.
    let editor_css = unwrap_global(style_block(&editor))
        .replace(
            "input[type=\"checkbox\"]:checked",
            ".mdnote-checkbox[data-checked=\"true\"]",
        )
        .replace("input[type=\"checkbox\"]", ".mdnote-checkbox");
    css.push_str(&editor_css);
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("editor.css");
    fs::write(out, css).unwrap();
}
