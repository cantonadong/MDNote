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

fn main() {
    slint_build::compile("ui/demo.slint").unwrap();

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
