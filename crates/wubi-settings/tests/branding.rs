//! Source-level compatibility contracts only; these tests never install the TIP
//! or execute the installation scripts or change the registry.
const INSTALL: &str = include_str!("../../../install/install.ps1");
const UNINSTALL: &str = include_str!("../../../install/uninstall.ps1");
const README: &str = include_str!("../../../README.md");
const SETTINGS: &str = include_str!("../src/main.rs");
const BRAND_ASSIGNMENT: &str = "$TipName = -join [char[]](0x7267, 0x9F99, 0x4E94, 0x7B14)";
const CLSID: &str = "{8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90}";

#[test]
fn installer_preserves_identity_and_registers_the_shared_icon() {
    assert!(INSTALL.is_ascii(), "Windows PowerShell 5.1 BOM-less compatibility");
    for required in [
        BRAND_ASSIGNMENT,
        CLSID,
        "{c3a7e5d1-4b92-4e68-9a1f-7d2c6e8b0f34}",
        "'0x00000804'",
        "'WubiIME'",
        "$ProfileDescription = $TipName",
        "Set-KeyDefault $clsidKey $TipName",
        "'assets\\mulong.ico'",
        "Test-Path -LiteralPath $IconPath -PathType Leaf",
        "$installedIcon = Join-Path $InstallDir 'mulong.ico'",
        "Copy-Item -LiteralPath $IconPath -Destination $installedIcon -Force",
        "-Name 'IconFile' -Value $installedIcon",
        "-Name 'IconIndex' -Value 0 -Type DWord",
        "Write-Host \"Installed $TipName.\"",
    ] {
        assert!(INSTALL.contains(required), "missing installer contract: {required}");
    }
    assert!(!INSTALL.contains("Wubi IME Replica"));
}

#[test]
fn uninstaller_cleans_only_payload_and_preserves_data_identity() {
    assert!(UNINSTALL.is_ascii());
    for required in [BRAND_ASSIGNMENT, CLSID, "'WubiIME'", "'mulong.ico'", "'wubi-roots.jpg'",
        "Write-Host \"Uninstalling $TipName\"", "Write-Host \"Uninstalled $TipName.\"",
        "if (@(Get-ChildItem -LiteralPath $InstallDir -Force).Count -eq 0)"] {
        assert!(UNINSTALL.contains(required), "missing uninstaller contract: {required}");
    }
    assert!(!UNINSTALL.contains("Wubi IME Replica"));
    assert!(!UNINSTALL.contains("APPDATA"), "must not delete user data");
}

#[test]
fn documentation_and_window_use_the_only_brand_without_renaming_internal_ids() {
    assert!(README.starts_with("# 牧龙五笔\n"));
    assert!(README.contains("assets/mulong.ico"));
    assert!(README.contains("%APPDATA%\\WubiIME\\pinyin_learning.txt"));
    assert!(SETTINGS.contains("const TITLE: &str = \"牧龙五笔 设置\";"));
    assert!(SETTINGS.contains("w!(\"WubiReplicaSettings\")"));
    assert!(SETTINGS.contains("hIcon: icons.large"));
    assert!(SETTINGS.contains("hIconSm: icons.small"));
    for old in ["五笔复刻", "Wubi IME Replica"] {
        assert!(!README.contains(old));
        assert!(!SETTINGS.contains(old));
    }
}
