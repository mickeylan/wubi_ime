//! GUIDs owned by this replica. They are independent of Microsoft's Wubi TIP
//! CLSIDs and profiles, so the replica can coexist with the Windows IME.

use windows::core::GUID;

/// CLSID of the Wubi replica text service (InprocServer32 = wubi_tsf.dll).
pub const CLSID_WUBI_TIP: GUID = GUID::from_u128(0x8e6f4b2c_0d71_4f5a_9b3e_6c2d8a1f5e90);

/// Language profile GUID registered under zh-CN (0x0804).
/// Referenced by `install/install.ps1` when writing the registry entries.
#[allow(dead_code)]
pub const GUID_WUBI_PROFILE: GUID = GUID::from_u128(0xc3a7e5d1_4b92_4e68_9a1f_7d2c6e8b0f34);
