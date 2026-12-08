// The runner includes the current production Protection/AES/Keychain functions
// verbatim. Only these API adapters scope the destructive cases to a test-only
// keychain; no default keychain, ACL, real vault or credential is modified.
extern crate security_framework as apple_security;
use apple_security::os::macos::keychain::{CreateOptions, SecKeychain};
use core_foundation::{array::CFArray, base::TCFType, string::CFString};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

mod security_framework {
    pub use apple_security::os;
    pub mod passwords {
        use super::super::*;
        use apple_security::{base::Result, passwords as api};
        use security_framework_sys::item::{kSecMatchSearchList, kSecUseKeychain};
        fn options(service: &str, account: &str, write: bool) -> api::PasswordOptions {
            // Fail the test before the real request if a startup regression
            // could display an authorization or unlock prompt.
            assert!(!SecKeychain::user_interaction_allowed().unwrap(),
                    "fixture refused an interactive Keychain request");
            let mut options = api::PasswordOptions::new_generic_password(service, account);
            if let Ok(path) = std::env::var("LINGER_TEST_KEYCHAIN") {
                let keychain = SecKeychain::open(path).expect("open isolated keychain");
                #[allow(deprecated)]
                unsafe {
                    options.query.push(if write {
                        (CFString::wrap_under_get_rule(kSecUseKeychain), keychain.into_CFType())
                    } else {
                        (CFString::wrap_under_get_rule(kSecMatchSearchList),
                         CFArray::from_CFTypes(&[keychain]).into_CFType())
                    });
                }
            }
            options
        }
        pub fn get_generic_password(service: &str, account: &str) -> Result<Vec<u8>> {
            api::generic_password(options(service, account, false))
        }
        pub fn set_generic_password(service: &str, account: &str, bytes: &[u8]) -> Result<()> {
            api::set_generic_password_options(bytes, options(service, account, true))
        }
        pub fn delete(service: &str, account: &str) -> Result<()> {
            api::delete_generic_password_options(options(service, account, false))
        }
    }
}
include!("production.rs");

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecKeychainLock(keychain: *mut std::ffi::c_void) -> i32;
    fn SecKeychainDelete(keychain: *mut std::ffi::c_void) -> i32;
}
const SERVICE: &str = "com.linger.account-vault.v1";
const TEST_PASSWORD: &str = "disposable-keychain-fixture-only";
const CONTENT: &[u8] = b"synthetic-vault-token-never-a-real-account";
fn passed(name: &str) { println!("PASS {name}"); }
fn child(mode: &str, dir: &Path, executable: &Path) {
    let result = Command::new(executable).arg(mode).arg(dir).output().unwrap();
    assert!(result.status.success(), "child {mode}: {}", String::from_utf8_lossy(&result.stderr));
    print!("{}", String::from_utf8_lossy(&result.stdout));
}
fn check_startup(mode: &str, dir: &Path) {
    let acquire = || {
        let protector = startup_protection(dir, true);
        if mode == "reopen" {
            let sealed = fs::read(dir.join("vault.bin")).unwrap();
            assert_eq!(protector.unwrap().open(&sealed).unwrap(), CONTENT);
        } else {
            assert!(matches!(protector, Err(ref e) if e == "keychain_authorization_required"));
        }
    };

    // A fresh process starts with system interaction enabled. Only production
    // startup code is responsible for silencing its requests here.
    assert!(SecKeychain::user_interaction_allowed().unwrap());
    acquire();
    assert!(SecKeychain::user_interaction_allowed().unwrap());

    let _no_prompts = SecKeychain::disable_user_interaction().unwrap();
    acquire();
    assert!(!SecKeychain::user_interaction_allowed().unwrap());

    if mode == "reopen" {
        passed("new-process-reloads-key-and-decrypts-without-a-prompt");
    } else {
        let account = format!("{:x}", Sha256::digest(dir.to_string_lossy().as_bytes()));
        let error = security_framework::passwords::get_generic_password(SERVICE, &account).unwrap_err();
        assert!(matches!(error.code(), -25308 | -25293), "unexpected Keychain result: {error}");
        passed(&format!("startup-{mode}-without-a-prompt-status-{}", error.code()));
    }
    passed(&format!("startup-{mode}-preserved-enabled-and-disabled-interaction-settings"));
}
fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap();
    let dir = PathBuf::from(args.next().unwrap());
    if matches!(mode.as_str(), "reopen" | "denied" | "locked") {
        check_startup(&mode, &dir);
        return;
    }
    let _no_prompts = SecKeychain::disable_user_interaction().unwrap();
    fs::create_dir_all(&dir).unwrap();
    let account = format!("{:x}", Sha256::digest(dir.to_string_lossy().as_bytes()));
    if mode == "default" {
        // A unique account derived from the disposable directory. The actual
        // production get/set APIs are used when LINGER_TEST_KEYCHAIN is absent.
        struct EntryCleanup(String);
        impl Drop for EntryCleanup {
            fn drop(&mut self) { let _ = security_framework::passwords::delete(SERVICE, &self.0); }
        }
        let _cleanup = EntryCleanup(account.clone());
        let p = startup_protection(&dir, false).unwrap();
        let sealed = p.seal(CONTENT).unwrap();
        assert_eq!(system_protection(&dir, true).unwrap().open(&sealed).unwrap(), CONTENT);
        security_framework::passwords::delete(SERVICE, &account).unwrap();
        assert!(security_framework::passwords::get_generic_password(SERVICE, &account).is_err());
        passed("default-keychain-production-api-create-reopen-delete-synthetic-entry");
        return;
    }
    let path = std::env::var("LINGER_TEST_KEYCHAIN").unwrap();
    let mut keychain = CreateOptions::new().password(TEST_PASSWORD).create(&path).unwrap();
    struct Cleanup(SecKeychain);
    impl Drop for Cleanup {
        fn drop(&mut self) { unsafe { assert_eq!(SecKeychainDelete(self.0.as_concrete_TypeRef().cast()), 0); } }
    }
    let _cleanup = Cleanup(keychain.clone());
    assert!(matches!(system_protection(&dir, true), Err(e) if e == "keychain_unavailable"));
    assert!(security_framework::passwords::get_generic_password(SERVICE, &account).is_err());
    passed("missing-key-for-existing-vault-fails-without-generating-replacement");
    let protector = system_protection(&dir, false).unwrap();
    let key = security_framework::passwords::get_generic_password(SERVICE, &account).unwrap();
    assert_eq!(key.len(), 32);
    let sealed = protector.seal(CONTENT).unwrap();
    assert!(sealed.starts_with(b"LVA1"));
    assert!(!sealed.windows(CONTENT.len()).any(|w| w == CONTENT));
    assert_ne!(sealed, protector.seal(CONTENT).unwrap());
    fs::write(dir.join("vault.bin"), &sealed).unwrap();
    assert_eq!(system_protection(&dir, true).unwrap().open(&sealed).unwrap(), CONTENT);
    passed("real-keychain-32-byte-key-and-production-aes-roundtrip-random-nonce");
    let mut damaged = sealed.clone(); *damaged.last_mut().unwrap() ^= 1;
    assert_eq!(protector.open(&damaged).unwrap_err(), "credential_open_failed");
    passed("ciphertext-tamper-rejected");
    child("reopen", &dir, &std::env::current_exe().unwrap());
    child("denied", &dir, &PathBuf::from(args.next().unwrap()));
    security_framework::passwords::delete(SERVICE, &account).unwrap();
    security_framework::passwords::set_generic_password(SERVICE, &account, b"short").unwrap();
    assert!(matches!(system_protection(&dir, true), Err(e) if e == "credential_key_invalid"));
    security_framework::passwords::delete(SERVICE, &account).unwrap();
    security_framework::passwords::set_generic_password(SERVICE, &account, &key).unwrap();
    passed("wrong-key-length-rejected-without-replacement");
    assert_eq!(unsafe { SecKeychainLock(keychain.as_concrete_TypeRef().cast()) }, 0);
    child("locked", &dir, &std::env::current_exe().unwrap());
    let code = security_framework::passwords::get_generic_password(SERVICE, &account).unwrap_err().code();
    assert!(code == -25308 || code == -25293, "unexpected locked-keychain result {code}");
    assert!(matches!(system_protection(&dir, true), Err(e) if e == "keychain_authorization_required"));
    assert!(matches!(system_protection(&dir, false), Err(e) if e == "keychain_authorization_required"));
    assert_eq!(fs::read(dir.join("vault.bin")).unwrap(), sealed);
    passed(&format!("locked-keychain-fresh-acquisition-blocked-status-{code}-no-plaintext-fallback"));
    // Record the actual lifetime boundary: the production protector caches the
    // key. Locking the OS keychain does not revoke an already acquired key.
    assert_eq!(protector.open(&sealed).unwrap(), CONTENT);
    passed("already-cached-key-remains-usable-after-lock-observed-boundary");
    keychain.unlock(Some(TEST_PASSWORD)).unwrap();
    assert_eq!(system_protection(&dir, true).unwrap().open(&sealed).unwrap(), CONTENT);
    passed("unlock-allows-reacquisition-and-decryption");
    security_framework::passwords::delete(SERVICE, &account).unwrap();
    assert!(matches!(system_protection(&dir, true), Err(e) if e == "keychain_unavailable"));
    assert_eq!(fs::read(dir.join("vault.bin")).unwrap(), sealed);
    passed("deleted-key-existing-ciphertext-preserved-no-replacement");
}
