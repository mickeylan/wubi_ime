//! Source-level contracts of the NSIS packaging. Like `branding.rs` these tests
//! only read files: they never run makensis, install the TIP or write registry.

const NSI: &str = include_str!("../../../install/nsis/mulong-wubi.nsi");
const IDENTITY: &str = include_str!("../../../install/nsis/identity.nsh");
const BASE: &str = include_str!("../../../install/nsis/base-payload.nsh");
const GPU: &str = include_str!("../../../install/nsis/gpu-payload.nsh");
const BUILD: &str = include_str!("../../../install/nsis/build-installer.ps1");

/// The `File "${PAYLOAD}\…"` entries of a payload manifest, in order.
fn payload_files(manifest: &str) -> Vec<&str> {
    manifest
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("File \"${PAYLOAD}\\")?
                .strip_suffix('"')
        })
        .collect()
}

#[test]
fn installer_source_is_unicode_and_shares_one_identity() {
    assert!(
        NSI.starts_with('\u{feff}'),
        "NSIS 3 reads a BOM-less source in the system code page, which garbles Chinese strings"
    );
    assert!(NSI.contains("Unicode true"));
    assert!(NSI.contains("!include \"identity.nsh\""));
    assert!(NSI.contains("!include \"base-payload.nsh\""));
    assert!(NSI.contains("!include \"gpu-payload.nsh\""));

    for required in [
        "{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}",
        "{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}",
        "\"0x00000804\"",
        "WubiIME",
        "{34745C63-B2F0-4784-8B67-5E12C8701A31}",
        "{13A016DF-560B-46CD-947A-4C3AF1E0E35D}",
        "{25504FB4-7BAB-4BC1-9C69-CF81890F0EF5}",
    ] {
        assert!(IDENTITY.contains(required), "identity.nsh is missing {required}");
    }
    // One definition only: the installer must use the shared values.
    assert!(!NSI.contains("{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}"));
    assert!(!NSI.contains("{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}"));
}

#[test]
fn base_payload_ships_code_only() {
    let files = payload_files(BASE);
    assert!(files.contains(&"wubi_tsf.dll"));
    assert!(files.contains(&"wubi-ai.exe"));
    assert!(files.contains(&"licenses\\llama.cpp-LICENSE.txt"));
    for forbidden in [".yaml", ".yml", ".lex", ".gguf", ".pdb", ".lib", ".exp"] {
        assert!(
            !files.iter().any(|name| name.to_lowercase().ends_with(forbidden)),
            "the base package must not contain {forbidden} data"
        );
    }
    assert!(
        !files.contains(&"ggml-cuda.dll"),
        "the CUDA backend belongs to the GPU add-on, not the base package"
    );
}

#[test]
fn gpu_payload_includes_the_private_cuda_runtime_and_license() {
    let files = payload_files(GPU);
    assert_eq!(files, [
        "ggml-cuda.dll", "cudart64_12.dll", "cublas64_12.dll",
        "cublasLt64_12.dll", r"licenses\NVIDIA-CUDA-EULA.txt",
    ]);
    assert!(files.iter().all(|name| !payload_files(BASE).contains(name)));
    assert!(NSI.contains("${GGML_ABI}"));
    // The add-on is a separate product compiled from the same source file.
    assert!(NSI.contains("!ifdef WUBI_GPU_ONLY"));
    assert!(NSI.contains("!ifndef WUBI_GPU_ONLY"));
    assert!(NSI.contains("Call RequireBaseInstall"), "the add-on must refuse to install alone");
}

#[test]
fn the_code_table_is_derived_on_the_target_machine() {
    // The base package converts this machine's own table; it never ships one.
    assert!(NSI.contains("import-lex"));
    assert!(NSI.contains("${WUBI_MS_TABLE}"));
    assert!(NSI.contains("--out"));
    assert!(
        NSI.contains("${If} ${FileExists} \"$INSTDIR\\${WUBI_TABLE}\""),
        "upgrades must keep the installed table"
    );
    assert!(
        !NSI.to_lowercase().contains(".gguf\""),
        "the installer must not reference a model file"
    );
    assert!(!NSI.contains("Hy-MT3"), "no development model path may be baked in");
}

#[test]
fn uninstall_removes_the_profile_and_keeps_user_data() {
    assert!(
        NSI.contains("InstallLayoutOrTip(w \"${WUBI_PROFILE_STRING}\", i 1)"),
        "the current user's input-method entry must be removed with ILOT_UNINSTALL"
    );
    assert!(
        !NSI.contains("$APPDATA"),
        "the user table, learning data and settings must survive uninstall"
    );
    assert!(NSI.contains("RMDir \"$INSTDIR\""));
    assert!(
        NSI.contains("RMDir \"$INSTDIR\\licenses\""),
        "only empty directories may be removed"
    );
}

#[test]
fn the_uninstaller_deletes_exactly_the_manifest() {
    for name in payload_files(BASE).iter().chain(payload_files(GPU).iter()) {
        assert!(
            NSI.contains(&format!("Delete \"$INSTDIR\\{name}\"")),
            "the uninstaller must delete {name} explicitly"
        );
    }
    assert!(
        !NSI.contains("Delete \"$INSTDIR\\ggml*"),
        "a wildcard delete can remove files the installer never placed"
    );
}

#[test]
fn the_version_comes_from_the_workspace_manifest() {
    assert!(IDENTITY.contains("!define /ifndef PRODUCT_VERSION"));
    assert!(BUILD.contains("Get-WorkspaceVersion"));
    assert!(BUILD.contains("/DPRODUCT_VERSION="));
    assert!(
        !NSI.contains("0.1.0"),
        "the installer takes its version from Cargo.toml, not from a second literal"
    );
}

#[test]
fn the_build_script_stages_before_it_compiles() {
    assert!(
        BUILD.is_ascii(),
        "Windows PowerShell 5.1 reads BOM-less UTF-8 scripts in the ANSI code page"
    );
    for required in [
        "$forbidden = @('.yaml', '.yml', '.lex', '.gguf'",
        "'ggml-cuda.dll'",
        "unlisted DLL",
        "llama.cpp build mismatch",
        "VerifyOnly",
        "makensis",
    ] {
        assert!(BUILD.contains(required), "missing build guard: {required}");
    }
    assert!(
        !BUILD.contains("wubi.yaml"),
        "staging must never copy a code table into a package"
    );
    assert!(
        !BUILD.contains("Start-Process"),
        "compiling the installer must not run it"
    );
}
