//! Registry data of the Explorer shell extension `pdfrust_shell.dll`
//! (crate `pdfrust-shellext`): a thumbnail provider and a preview handler
//! for `.pdf`, registered per user below `HKEY_CURRENT_USER` (no
//! administrator rights).
//!
//! Pure functions only: [`entries`] lists the values to write on install,
//! [`removal`] what to delete on uninstall; nothing here touches the
//! registry. The same file is compiled into the DLL (its
//! `DllRegisterServer` / `DllUnregisterServer` write exactly this list), so
//! it must stay self-contained: no `crate::` / `super::` paths.
//!
//! Every key path is relative to `HKEY_CURRENT_USER` and starts with
//! `Software\`, so the installer's test mode can put it below its test key
//! by replacing that prefix.
//!
//! Class identifiers (invented for Velor, fixed forever: Explorer's
//! thumbnail cache and the registrations of older versions refer to them):
//! * [`THUMBNAIL_CLSID`] `{7C3B1A52-4E0D-4F8B-9A61-2D5E8C40B7F1}`: the
//!   thumbnail provider (`IInitializeWithStream` + `IThumbnailProvider`).
//! * [`PREVIEW_CLSID`] `{A4E9C2D7-5B13-4C6E-8F02-91D7B3E6A5C8}`: the preview
//!   handler (`IInitializeWithStream` + `IPreviewHandler` + ...).
//! * [`PREVIEW_APPID`] `{3F6D8E21-C7A4-4B59-B0E3-6A1C9D2F4E87}`: the AppID
//!   that runs the preview handler in its own `prevhost.exe` surrogate.
//!
//! Process isolation stays on: `DisableProcessIsolation` is never written,
//! so thumbnails are extracted out of Explorer's process (Windows' isolated
//! thumbnail host) and previews run in `prevhost.exe`.

#![allow(dead_code)]

use std::path::Path;

/// Thumbnail provider class.
pub const THUMBNAIL_CLSID: &str = "{7C3B1A52-4E0D-4F8B-9A61-2D5E8C40B7F1}";
/// Preview handler class.
pub const PREVIEW_CLSID: &str = "{A4E9C2D7-5B13-4C6E-8F02-91D7B3E6A5C8}";
/// The preview handler's surrogate (`prevhost.exe`) AppID.
pub const PREVIEW_APPID: &str = "{3F6D8E21-C7A4-4B59-B0E3-6A1C9D2F4E87}";
/// The `ShellEx` slot of thumbnail providers (`IID_IThumbnailProvider`).
pub const THUMBNAIL_SHELLEX: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
/// The `ShellEx` slot of preview handlers (`IID_IPreviewHandler`).
pub const PREVIEW_SHELLEX: &str = "{8895B1C6-B41F-4C1C-A562-0D564250836F}";
/// File name of the DLL; it is installed next to `Velor.exe`.
pub const DLL_NAME: &str = "pdfrust_shell.dll";
/// The application's ProgID (`install::PROG_ID` is this one; defined here
/// because this file is also compiled into the DLL).
pub const PROG_ID: &str = "Velor.Document";
/// The 64-bit preview host. `REG_EXPAND_SZ`, expanded by COM.
pub const PREVHOST: &str = r"%SystemRoot%\system32\prevhost.exe";

const THUMBNAIL_NAME: &str = "Velor PDF Thumbnail Provider";
const PREVIEW_NAME: &str = "Velor PDF Preview Handler";
const CLASSES: &str = r"Software\Classes";
/// The list of preview handlers Explorer offers (a shared key: only our
/// value is ours).
pub const PREVIEW_HANDLERS: &str = r"Software\Microsoft\Windows\CurrentVersion\PreviewHandlers";

/// Registry data types used here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegData {
    /// `REG_SZ`.
    Sz(String),
    /// `REG_EXPAND_SZ` (environment variables expanded by the reader).
    ExpandSz(String),
}

/// One value to write. `key` is below `HKEY_CURRENT_USER` (created with
/// its parents); `name` `None` is the key's default value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegValue {
    pub key: String,
    pub name: Option<String>,
    pub data: RegData,
}

/// One thing to delete on uninstall (paths below `HKEY_CURRENT_USER`).
/// Missing keys and values are not an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegKey {
    /// The key and everything below it (keys only Velor writes).
    Tree(String),
    /// The key and everything below it, but only while its default value
    /// is still `expected` (case-insensitive): association slots that
    /// another program may have taken over since are left alone.
    TreeIfDefault { key: String, expected: String },
    /// One value of a shared key; the key itself stays.
    Value { key: String, name: String },
}

/// The `ShellEx` parents the two handlers are associated through: the
/// extension itself (whatever program is the default), Windows' per-type
/// fallback, and Velor's own ProgID (used first when Velor is the
/// default PDF app).
fn association_parents() -> [String; 3] {
    [format!(r"{CLASSES}\.pdf"), format!(r"{CLASSES}\SystemFileAssociations\.pdf"), format!(r"{CLASSES}\{PROG_ID}")]
}

/// `path` as COM must see it in `InprocServer32`: the plain absolute path,
/// without quotes (COM passes the value to `LoadLibraryEx` as it is, so
/// quotes would be part of the file name; spaces and commas need none)
/// and without the `\\?\` verbatim prefix `std::fs::canonicalize` adds.
pub fn dll_path_value(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

fn sz(key: impl Into<String>, name: Option<&str>, data: impl Into<String>) -> RegValue {
    RegValue { key: key.into(), name: name.map(str::to_string), data: RegData::Sz(data.into()) }
}

/// Everything to write for the DLL at `dll_path` (absolute; normally
/// `<program folder>\pdfrust_shell.dll`), in order: the classes first, the
/// associations that point at them last (an install interrupted half way
/// never leaves an association to a class that does not exist).
pub fn entries(dll_path: &Path) -> Vec<RegValue> {
    let dll = dll_path_value(dll_path);
    let mut v = Vec::new();
    for (clsid, name) in [(THUMBNAIL_CLSID, THUMBNAIL_NAME), (PREVIEW_CLSID, PREVIEW_NAME)] {
        let key = format!(r"{CLASSES}\CLSID\{clsid}");
        v.push(sz(key.clone(), None, name));
        v.push(sz(format!(r"{key}\InprocServer32"), None, dll.clone()));
        v.push(sz(format!(r"{key}\InprocServer32"), Some("ThreadingModel"), "Apartment"));
        if clsid == PREVIEW_CLSID {
            v.push(sz(key.clone(), Some("DisplayName"), PREVIEW_NAME));
            v.push(sz(key, Some("AppID"), PREVIEW_APPID));
        }
    }
    let appid = format!(r"{CLASSES}\AppID\{PREVIEW_APPID}");
    v.push(sz(appid.clone(), None, PREVIEW_NAME));
    v.push(RegValue { key: appid, name: Some("DllSurrogate".into()), data: RegData::ExpandSz(PREVHOST.into()) });
    for parent in association_parents() {
        v.push(sz(format!(r"{parent}\ShellEx\{THUMBNAIL_SHELLEX}"), None, THUMBNAIL_CLSID));
        v.push(sz(format!(r"{parent}\ShellEx\{PREVIEW_SHELLEX}"), None, PREVIEW_CLSID));
    }
    v.push(sz(PREVIEW_HANDLERS, Some(PREVIEW_CLSID), PREVIEW_NAME));
    v
}

/// Everything to delete on uninstall, in order: the associations first,
/// then the classes they pointed at.
pub fn removal() -> Vec<RegKey> {
    let mut v = vec![RegKey::Value { key: PREVIEW_HANDLERS.into(), name: PREVIEW_CLSID.into() }];
    for parent in association_parents() {
        v.push(RegKey::TreeIfDefault { key: format!(r"{parent}\ShellEx\{THUMBNAIL_SHELLEX}"), expected: THUMBNAIL_CLSID.into() });
        v.push(RegKey::TreeIfDefault { key: format!(r"{parent}\ShellEx\{PREVIEW_SHELLEX}"), expected: PREVIEW_CLSID.into() });
    }
    v.push(RegKey::Tree(format!(r"{CLASSES}\AppID\{PREVIEW_APPID}")));
    v.push(RegKey::Tree(format!(r"{CLASSES}\CLSID\{THUMBNAIL_CLSID}")));
    v.push(RegKey::Tree(format!(r"{CLASSES}\CLSID\{PREVIEW_CLSID}")));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn find<'a>(v: &'a [RegValue], key: &str, name: Option<&str>) -> &'a RegData {
        &v.iter().find(|e| e.key == key && e.name.as_deref() == name).unwrap_or_else(|| panic!("{key} {name:?}")).data
    }

    fn is_guid(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 38
            && b[0] == b'{'
            && b[37] == b'}'
            && b[1..37].iter().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { *c == b'-' } else { c.is_ascii_hexdigit() })
    }

    #[test]
    fn identifiers_are_well_formed_and_distinct() {
        let all = [THUMBNAIL_CLSID, PREVIEW_CLSID, PREVIEW_APPID, THUMBNAIL_SHELLEX, PREVIEW_SHELLEX];
        for g in all {
            assert!(is_guid(g), "{g}");
        }
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert!(!a.eq_ignore_ascii_case(b));
            }
        }
    }

    #[test]
    fn classes_point_at_the_dll_unquoted() {
        for path in [
            r"C:\Users\Ana Marić\AppData\Local\Programs\Velor\pdfrust_shell.dll",
            r"C:\Program Files\A, B & C\pdfrust_shell.dll",
            r"D:\žćčšđ\日本語\pdfrust_shell.dll",
        ] {
            let v = entries(&PathBuf::from(path));
            for clsid in [THUMBNAIL_CLSID, PREVIEW_CLSID] {
                let key = format!(r"Software\Classes\CLSID\{clsid}\InprocServer32");
                assert_eq!(find(&v, &key, None), &RegData::Sz(path.to_string()), "verbatim, no quotes");
                assert_eq!(find(&v, &key, Some("ThreadingModel")), &RegData::Sz("Apartment".into()));
            }
        }
    }

    #[test]
    fn verbatim_prefixes_are_removed() {
        assert_eq!(dll_path_value(Path::new(r"\\?\C:\Some Dir\pdfrust_shell.dll")), r"C:\Some Dir\pdfrust_shell.dll");
        assert_eq!(dll_path_value(Path::new(r"\\?\UNC\server\share\x.dll")), r"\\server\share\x.dll");
        assert_eq!(dll_path_value(Path::new(r"\\server\share\x.dll")), r"\\server\share\x.dll");
    }

    #[test]
    fn preview_handler_runs_in_its_own_prevhost() {
        let v = entries(Path::new(r"C:\p\pdfrust_shell.dll"));
        let clsid = format!(r"Software\Classes\CLSID\{PREVIEW_CLSID}");
        assert_eq!(find(&v, &clsid, Some("AppID")), &RegData::Sz(PREVIEW_APPID.into()));
        let appid = format!(r"Software\Classes\AppID\{PREVIEW_APPID}");
        assert_eq!(find(&v, &appid, Some("DllSurrogate")), &RegData::ExpandSz(PREVHOST.into()));
        assert_eq!(find(&v, PREVIEW_HANDLERS, Some(PREVIEW_CLSID)), &RegData::Sz(PREVIEW_NAME.into()));
        // Isolation stays on; nothing is written outside HKCU\Software.
        assert!(v.iter().all(|e| e.name.as_deref() != Some("DisableProcessIsolation")));
        assert!(v.iter().all(|e| e.key.starts_with(r"Software\")));
    }

    #[test]
    fn associations_follow_the_classes() {
        let v = entries(Path::new(r"C:\p\pdfrust_shell.dll"));
        for parent in [r"Software\Classes\.pdf", r"Software\Classes\SystemFileAssociations\.pdf", r"Software\Classes\Velor.Document"] {
            let t = format!(r"{parent}\ShellEx\{THUMBNAIL_SHELLEX}");
            let p = format!(r"{parent}\ShellEx\{PREVIEW_SHELLEX}");
            assert_eq!(find(&v, &t, None), &RegData::Sz(THUMBNAIL_CLSID.into()));
            assert_eq!(find(&v, &p, None), &RegData::Sz(PREVIEW_CLSID.into()));
            let first_assoc = v.iter().position(|e| e.key == t).unwrap();
            let last_class = v.iter().rposition(|e| e.key.contains(r"\CLSID\") || e.key.contains(r"\AppID\")).unwrap();
            assert!(last_class < first_assoc);
        }
    }

    #[test]
    fn removal_undoes_every_key_and_spares_shared_ones() {
        let r = removal();
        let v = entries(Path::new(r"C:\p\pdfrust_shell.dll"));
        // Every written value is covered by a removal entry.
        for e in &v {
            let covered = r.iter().any(|k| match k {
                RegKey::Tree(key) | RegKey::TreeIfDefault { key, .. } => e.key == *key || e.key.starts_with(&format!(r"{key}\")),
                RegKey::Value { key, name } => e.key == *key && e.name.as_deref() == Some(name.as_str()),
            });
            assert!(covered, "{e:?}");
        }
        // Shared keys are never deleted as a whole.
        for k in &r {
            if let RegKey::Tree(key) = k {
                assert!(key.contains(r"\CLSID\{") || key.contains(r"\AppID\{"), "{key}");
            }
            if let RegKey::TreeIfDefault { key, expected } = k {
                assert!(key.contains(r"\ShellEx\{"));
                assert!(expected == THUMBNAIL_CLSID || expected == PREVIEW_CLSID);
            }
        }
        assert!(!r.iter().any(|k| matches!(k, RegKey::Tree(key) if key == PREVIEW_HANDLERS)));
        // Associations go before the classes.
        let first_class = r.iter().position(|k| matches!(k, RegKey::Tree(_))).unwrap();
        assert!(r[first_class..].iter().all(|k| matches!(k, RegKey::Tree(_))));
    }
}
