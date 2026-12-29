use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_TARGET: &str = "x86_64-unknown-linux-gnu";
const DEFAULT_CPU: &str = "x86-64-v3";

fn find_artifact(env_var: &str, filename: &str, dev_rel_candidates: &[&str]) -> Option<PathBuf> {
    if let Ok(val) = env::var(env_var) {
        let p = PathBuf::from(val);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(filename);
            if sibling.exists() {
                return Some(sibling);
            }
            let lib_dir = dir.join("..").join("lib").join(filename);
            if lib_dir.exists() {
                return Some(lib_dir);
            }
            let rel_release = dir.join("..").join("target").join("release").join(filename);
            if rel_release.exists() {
                return Some(rel_release);
            }
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in dev_rel_candidates {
        let p = manifest_dir.join(rel);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn canonical_or_raw(p: PathBuf) -> String {
    p.canonicalize().unwrap_or(p).display().to_string()
}

fn has_flag_prefix(flags: &str, needle: &str) -> bool {
    flags.split_whitespace().any(|tok| tok.contains(needle))
}

fn is_target_subcommand(cmd: &str) -> bool {
    matches!(
        cmd,
        "build" | "b" | "run" | "r" | "test" | "t" | "bench" | "check" | "c" | "rustc"
    )
}

fn has_explicit_target(args: &[String]) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        if a == "--target" || a.starts_with("--target=") {
            return true;
        }
    }
    false
}

fn main() -> ExitCode {
    let mut raw_args: Vec<String> = env::args().skip(1).collect();
    if raw_args.first().map(|s| s.as_str()) == Some("ftlc") {
        raw_args.remove(0);
    }

    let toolchain = env::var("FTLC_TOOLCHAIN").unwrap_or_else(|_| "nightly".to_string());
    let target_cpu = env::var("FTLC_TARGET_CPU").unwrap_or_else(|_| DEFAULT_CPU.to_string());

    let codegen_so = find_artifact(
        "FTLC_CODEGEN_SO",
        "librustc_codegen_ftlc.so",
        &[
            "../../target/release/librustc_codegen_ftlc.so",
            "../../lib/librustc_codegen_ftlc.so",
        ],
    );
    let backend_so = find_artifact(
        "FTLC_BACKEND_LIB",
        "libftlc_backend.so",
        &[
            "../../build/libftlc_backend.so",
            "../../lib/libftlc_backend.so",
        ],
    );

    match raw_args.first().map(|s| s.as_str()) {
        Some("--version") | Some("-V") => {
            println!("cargo-ftlc {VERSION}");
            println!("  toolchain:  +{toolchain}");
            println!("  target-cpu: {target_cpu}");
            println!(
                "  codegen:    {}",
                codegen_so
                    .as_ref()
                    .map(|p| canonical_or_raw(p.clone()))
                    .unwrap_or_else(|| "<not found>".to_string())
            );
            println!(
                "  backend:    {}",
                backend_so
                    .as_ref()
                    .map(|p| canonical_or_raw(p.clone()))
                    .unwrap_or_else(|| "<not found>".to_string())
            );
            return ExitCode::SUCCESS;
        }
        Some("--help") | Some("-h") | None => {
            println!("cargo-ftlc {VERSION} — Cargo wrapper for rustc_codegen_ftlc");
            println!();
            println!("Usage:");
            println!("  cargo ftlc <build|run|test|bench|check|rustc> [CARGO_ARGS...]");
            println!();
            println!("Environment overrides:");
            println!("  FTLC_CODEGEN_SO   Path to librustc_codegen_ftlc.so");
            println!("  FTLC_BACKEND_LIB  Path to libftlc_backend.so");
            println!("  FTLC_TOOLCHAIN    Rustup toolchain (default: nightly)");
            println!("  FTLC_TARGET_CPU   Default -C target-cpu (default: {DEFAULT_CPU})");
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    let codegen_so = match codegen_so {
        Some(p) => canonical_or_raw(p),
        None => {
            eprintln!("cargo-ftlc: error: could not locate librustc_codegen_ftlc.so (set FTLC_CODEGEN_SO)");
            return ExitCode::FAILURE;
        }
    };
    let backend_so = match backend_so {
        Some(p) => canonical_or_raw(p),
        None => {
            eprintln!("cargo-ftlc: error: could not locate libftlc_backend.so (set FTLC_BACKEND_LIB)");
            return ExitCode::FAILURE;
        }
    };

    let subcmd = raw_args[0].as_str();
    let is_test = matches!(subcmd, "test" | "t" | "bench");

    let mut rustflags = env::var("RUSTFLAGS").unwrap_or_default();
    let push_flag = |dst: &mut String, flag: &str| {
        if !dst.is_empty() {
            dst.push(' ');
        }
        dst.push_str(flag);
    };

    if !has_flag_prefix(&rustflags, "codegen-backend=") {
        push_flag(&mut rustflags, &format!("-Z codegen-backend={codegen_so}"));
    }
    if !has_flag_prefix(&rustflags, "panic=") {
        push_flag(&mut rustflags, "-C panic=abort");
    }
    if !has_flag_prefix(&rustflags, "target-cpu=") {
        push_flag(&mut rustflags, &format!("-C target-cpu={target_cpu}"));
    }
    if is_test && !has_flag_prefix(&rustflags, "panic-abort-tests") {
        push_flag(&mut rustflags, "-Z panic-abort-tests");
    }

    let mut cargo_args: Vec<String> = Vec::with_capacity(raw_args.len() + 3);
    cargo_args.push(format!("+{toolchain}"));
    cargo_args.push(raw_args[0].clone());
    if is_target_subcommand(subcmd) && !has_explicit_target(&raw_args) {
        cargo_args.push("--target".to_string());
        cargo_args.push(DEFAULT_TARGET.to_string());
    }
    cargo_args.extend(raw_args.into_iter().skip(1));

    let mut cmd = Command::new("cargo");
    cmd.args(&cargo_args)
        .env("RUSTFLAGS", rustflags)
        .env("CARGO_PROFILE_RELEASE_LTO", "off")
        .env("CARGO_PROFILE_BENCH_LTO", "off")
        .env("RUSTC_WRAPPER", "")
        .env("FTLC_BACKEND_LIB", backend_so);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("cargo-ftlc: failed to exec cargo: {err}");
        ExitCode::FAILURE
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(s) if s.success() => ExitCode::SUCCESS,
            Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
            Err(e) => {
                eprintln!("cargo-ftlc: failed to run cargo: {e}");
                ExitCode::FAILURE
            }
        }
    }
}
