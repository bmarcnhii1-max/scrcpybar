use std::path::{Path, PathBuf};

fn find_first(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.exists()).cloned()
}

fn copy_to_out(src: &Path, name: &str) -> bool {
    let dst = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(name);
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::copy(src, &dst) {
        Ok(_) => true,
        Err(e) => {
            println!("cargo:warning=payload copy failed for {}: {e}", src.display());
            false
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.join("../..");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    println!("cargo::rustc-check-cfg=cfg(has_widget_payload)");
    println!("cargo::rustc-check-cfg=cfg(has_companion_apk)");
    println!("cargo::rustc-check-cfg=cfg(has_applogo)");
    println!("cargo::rustc-check-cfg=cfg(has_silence)");

    // Widget MSIX/CER from the UWP build output (newest Debug_Test package).
    let mut msix: Option<PathBuf> = std::env::var_os("SCRCPYBAR_WIDGET_MSIX").map(PathBuf::from);
    let mut cer: Option<PathBuf> = std::env::var_os("SCRCPYBAR_WIDGET_CER").map(PathBuf::from);
    if msix.is_none() {
        let packages = repo_root.join("ScrcpyBar.Widget/AppPackages");
        let mut found: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for entry in entries.flatten() {
                let dir = entry.path();
                if dir.is_dir() {
                    if let Ok(files) = std::fs::read_dir(&dir) {
                        for f in files.flatten() {
                            let p = f.path();
                            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                            if name.ends_with(".msix") && name.contains("_Debug") {
                                found.push(p);
                            }
                        }
                    }
                }
            }
        }
        found.sort();
        // Prefer the Debug_Test package (what rebuild_and_deploy.ps1 produces).
        msix = found
            .into_iter()
            .max_by_key(|p| {
                let s = p.display().to_string();
                (s.contains("Debug_Test"), p.clone())
            });
        if let Some(m) = &msix {
            cer = Some(m.with_extension("cer"));
            if cer.as_ref().map(|c| !c.exists()).unwrap_or(true) {
                cer = None;
            }
        }
    }
    let has_widget = match (&msix, &cer) {
        (Some(m), Some(c)) => copy_to_out(m, "widget.msix") && copy_to_out(c, "widget.cer"),
        _ => false,
    };
    if has_widget {
        println!("cargo:rustc-cfg=has_widget_payload");
    }

    let apk = std::env::var_os("SCRCPYBAR_COMPANION_APK")
        .map(PathBuf::from)
        .or_else(|| {
            find_first(&[repo_root.join("ScrcpyBar.Android/app/build/outputs/apk/debug/app-debug.apk")])
        });
    // Debug-signed APK is kept deliberately: a release key would break updates
    // on phones that already run the debug-signed companion (ADR-010).
    if let Some(apk) = apk {
        if copy_to_out(&apk, "companion.apk") {
            println!("cargo:rustc-cfg=has_companion_apk");
        }
    }

    let logo = find_first(&[repo_root.join("ScrcpyBar.Widget/Assets/Square150x150Logo.scale-200.png")]);
    if let Some(logo) = logo {
        if copy_to_out(&logo, "applogo.png") {
            println!("cargo:rustc-cfg=has_applogo");
        }
    }

    let silence = find_first(&[
        repo_root.join("rust/app/assets/silence.wav"),
        repo_root.join("ScrcpyBar.Bridge/silence.wav"),
    ]);
    if let Some(s) = silence {
        if copy_to_out(&s, "silence.wav") {
            println!("cargo:rustc-cfg=has_silence");
        }
    }

    // Pinned lyrics: copy each file, generate a bundled() provider function.
    let pinned_dir = out_dir.join("pinned");
    let _ = std::fs::create_dir_all(&pinned_dir);
    let mut entries: Vec<(String, String)> = Vec::new();
    let src_dir = find_first(&[
        repo_root.join("rust/app/assets/pinned"),
        repo_root.join("ScrcpyBar.Bridge/PinnedLyrics"),
    ])
    .unwrap_or_else(|| repo_root.join("rust/app/assets/pinned"));
    if let Ok(files) = std::fs::read_dir(&src_dir) {
        for f in files.flatten() {
            let p = f.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "ttml" || ext == "lrc" {
                let file_name = p.file_name().unwrap().to_string_lossy().to_string();
                let dst = pinned_dir.join(&file_name);
                if std::fs::copy(&p, &dst).is_ok() {
                    let stem = p.file_stem().unwrap().to_string_lossy().to_string();
                    entries.push((stem, file_name));
                }
            }
        }
    }
    entries.sort();
    let mut generated = String::from("pub fn bundled_lyrics() -> Vec<(String, String)> {\n    vec![");
    for (stem, file) in &entries {
        generated.push_str(&format!(
            "\n        (\"{}\".to_string(), include_str!(\"{}\").to_string()),",
            stem.replace('\\', "\\\\").replace('"', "\\\""),
            dst_rel(&pinned_dir, file)
        ));
    }
    generated.push_str("\n    ]\n}\n");
    let _ = std::fs::write(out_dir.join("pinned.rs"), generated);

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SCRCPYBAR_WIDGET_MSIX");
    println!("cargo:rerun-if-env-changed=SCRCPYBAR_WIDGET_CER");
    println!("cargo:rerun-if-env-changed=SCRCPYBAR_COMPANION_APK");
}

fn dst_rel(dir: &Path, file: &str) -> String {
    dir.join(file).display().to_string().replace('\\', "/")
}