use std::env;
use std::path::PathBuf;
use std::process::Command;

fn parse_deployment_target(raw: Option<String>) -> String {
    let Some(val) = raw else {
        return "14.0".to_string();
    };
    let trimmed = val.trim();
    let mut parts = trimmed.split('.');
    let major = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    if major < 14 {
        "14.0".to_string()
    } else if parts.next().is_some() {
        trimmed.to_string()
    } else {
        format!("{major}.{minor}")
    }
}

fn extract_runtime_library_paths(json: &str) -> Vec<String> {
    let Some(key_idx) = json.find("\"runtimeLibraryPaths\"") else {
        return Vec::new();
    };
    let rest = &json[key_idx..];
    let Some(open_idx) = rest.find('[') else {
        return Vec::new();
    };
    let after_open = &rest[open_idx + 1..];
    let Some(close_idx) = after_open.find(']') else {
        return Vec::new();
    };
    let body = &after_open[..close_idx];
    let mut paths = Vec::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut s = String::new();
        let mut escaped = false;
        for inner in chars.by_ref() {
            if escaped {
                s.push(inner);
                escaped = false;
            } else if inner == '\\' {
                escaped = true;
            } else if inner == '"' {
                break;
            } else {
                s.push(inner);
            }
        }
        if !s.is_empty() {
            paths.push(s);
        }
    }
    paths
}

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let desktop_enabled = env::var_os("CARGO_FEATURE_DESKTOP_CONTROL").is_some();
    if target_os != "macos" || !desktop_enabled {
        return;
    }

    let src = "native/macos/AutarkyMacBridge.swift";
    println!("cargo:rerun-if-changed={src}");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => panic!("unsupported macos target arch for swift bridge: {other:?}"),
    };
    let deploy = parse_deployment_target(env::var("MACOSX_DEPLOYMENT_TARGET").ok());
    let triple = format!("{arch}-apple-macosx{deploy}");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let lib_path = out_dir.join("libautarky_mac_bridge.a");

    let status = Command::new("swiftc")
        .args([
            "-emit-library",
            "-static",
            "-parse-as-library",
            "-module-name",
            "AutarkyMacBridge",
            "-target",
            &triple,
            "-O",
            "-o",
        ])
        .arg(&lib_path)
        .arg(src)
        .status()
        .expect("failed to invoke swiftc");
    assert!(status.success(), "swiftc failed compiling {src} for {triple}");

    let info_out = Command::new("swiftc")
        .args(["-target", &triple, "-print-target-info"])
        .output()
        .expect("failed to query swiftc -print-target-info");
    assert!(
        info_out.status.success(),
        "swiftc -print-target-info failed for {triple}"
    );
    let info_json = String::from_utf8_lossy(&info_out.stdout);
    for path in extract_runtime_library_paths(&info_json) {
        println!("cargo:rustc-link-search=native={path}");
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=autarky_mac_bridge");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    for framework in [
        "ScreenCaptureKit",
        "CoreGraphics",
        "AppKit",
        "ApplicationServices",
        "CoreFoundation",
        "ImageIO",
        "UniformTypeIdentifiers",
        "Carbon",
        "Foundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
