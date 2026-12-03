//! Where the sign-in secrets live on Linux.
//!
//! Every crate keeps its secrets through `keyring::Entry::new`. On Linux keyring's default is
//! the kernel keyring (keyutils), which is emptied at every reboot: the accounts had to sign in
//! again after each one. [`install`] makes the default the Secret Service (GNOME Keyring,
//! KWallet), which keeps them on disk, with the kernel keyring as the fallback when no Secret
//! Service runs. A secret still in the kernel keyring moves to the Secret Service the first
//! time it's read. keyring's own `linux-native-sync-persistent` store can't serve: its write
//! fails when the Secret Service is missing, and it never moves the old secrets.
//!
//! Windows and macOS keep their system's store; there [`install`] does nothing.

#[cfg(any(target_os = "linux", test))]
use keyring::credential::CredentialApi;

/// One secret in two stores: `m`, the main one (the Secret Service), and `o`, the old one (the
/// kernel keyring). A copy in `o` exists only when it's newer than `m`'s, because every write
/// that reaches `m` deletes it: written while `m` was missing, or from before `m` was used.
#[cfg(any(target_os = "linux", test))]
struct Layered<M, O> {
    m: M,
    o: O,
}

/// One secret operation at a time: a read moving an old copy to `m` while a write lands there
/// would otherwise put the older value back over the newer one.
#[cfg(any(target_os = "linux", test))]
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(target_os = "linux", test))]
impl<M: CredentialApi + 'static, O: CredentialApi + 'static> CredentialApi for Layered<M, O> {
    /// Into `m`, and the old store's copy goes; when `m` is missing or locked, into the old
    /// store. Any other refusal of `m`'s is the caller's to see.
    fn set_secret(&self, secret: &[u8]) -> keyring::Result<()> {
        let _one = one_at_a_time();
        match self.m.set_secret(secret) {
            Ok(()) => {
                let _ = self.o.delete_credential();
                Ok(())
            }
            Err(keyring::Error::PlatformFailure(_) | keyring::Error::NoStorageAccess(_)) => self.o.set_secret(secret),
            Err(e) => Err(e),
        }
    }

    /// The old store's copy first, as it is the newer one; it moves to `m`, and leaves the old
    /// store only once `m` has it.
    fn get_secret(&self) -> keyring::Result<Vec<u8>> {
        let _one = one_at_a_time();
        match self.o.get_secret() {
            Ok(secret) => {
                if self.m.set_secret(&secret).is_ok() {
                    let _ = self.o.delete_credential();
                }
                Ok(secret)
            }
            Err(_) => self.m.get_secret(),
        }
    }

    /// From both stores; done when either had it.
    fn delete_credential(&self) -> keyring::Result<()> {
        let _one = one_at_a_time();
        let m = self.m.delete_credential();
        let o = self.o.delete_credential();
        match (m, o) {
            (Err(e), Err(_)) => Err(e),
            _ => Ok(()),
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Makes each `keyring::Entry` a [`Layered`] of the Secret Service over the kernel keyring.
/// The kernel keyring's key reads `keyring-rs:{user}@{service}`, as keyring's default wrote it,
/// so the secrets saved before still turn up. Where the kernel keyring can't be opened (a
/// sandbox blocking keyctl), the Secret Service alone.
#[cfg(target_os = "linux")]
struct Builder;

#[cfg(target_os = "linux")]
impl keyring::credential::CredentialBuilderApi for Builder {
    fn build(&self, target: Option<&str>, service: &str, user: &str) -> keyring::Result<Box<keyring::Credential>> {
        let m = keyring::secret_service::SsCredential::new_with_target(target, service, user)?;
        Ok(match keyring::keyutils::KeyutilsCredential::new_with_target(target, service, user) {
            Ok(o) => Box::new(Layered { m, o }),
            Err(_) => Box::new(m),
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn persistence(&self) -> keyring::credential::CredentialPersistence {
        keyring::credential::CredentialPersistence::UntilDelete
    }
}

/// Sets where every `keyring::Entry` keeps its secret: on Linux the Secret Service, falling
/// back to the kernel keyring; elsewhere it leaves the system's store. Call it before any entry.
pub fn install() {
    #[cfg(target_os = "linux")]
    keyring::set_default_credential_builder(Box::new(Builder));
}

#[cfg(test)]
mod tests {
    use keyring::credential::CredentialApi;
    use keyring::mock::MockCredential;
    use keyring::Error;

    use super::Layered;

    fn stores() -> Layered<MockCredential, MockCredential> {
        Layered { m: MockCredential::default(), o: MockCredential::default() }
    }

    /// What the mock store holds, read without going through its API.
    fn held(store: &MockCredential) -> Option<Vec<u8>> {
        store.inner.lock().unwrap().borrow().secret.clone()
    }

    fn failure() -> Error {
        Error::PlatformFailure("no Secret Service".into())
    }

    #[test]
    fn a_read_moves_the_old_stores_secret() {
        let s = stores();
        s.o.set_secret(b"old").unwrap();
        assert_eq!(s.get_secret().unwrap(), b"old");
        assert_eq!(held(&s.m).as_deref(), Some(&b"old"[..]));
        assert_eq!(held(&s.o), None);
    }

    #[test]
    fn a_read_keeps_the_old_copy_when_the_move_fails() {
        let s = stores();
        s.o.set_secret(b"old").unwrap();
        s.m.set_error(failure());
        assert_eq!(s.get_secret().unwrap(), b"old");
        assert_eq!(held(&s.m), None);
        assert_eq!(held(&s.o).as_deref(), Some(&b"old"[..]));
    }

    #[test]
    fn a_read_finds_the_main_stores_secret() {
        let s = stores();
        s.m.set_secret(b"main").unwrap();
        assert_eq!(s.get_secret().unwrap(), b"main");
        assert_eq!(held(&s.m).as_deref(), Some(&b"main"[..]));
        assert_eq!(held(&s.o), None);
    }

    #[test]
    fn a_read_prefers_the_newer_old_copy() {
        let s = stores();
        s.m.set_secret(b"stale").unwrap();
        s.o.set_secret(b"newer").unwrap();
        assert_eq!(s.get_secret().unwrap(), b"newer");
        assert_eq!(held(&s.m).as_deref(), Some(&b"newer"[..]));
        assert_eq!(held(&s.o), None);
    }

    #[test]
    fn a_write_goes_to_the_main_store_and_drops_the_old_copy() {
        let s = stores();
        s.o.set_secret(b"old").unwrap();
        s.set_secret(b"new").unwrap();
        assert_eq!(held(&s.m).as_deref(), Some(&b"new"[..]));
        assert_eq!(held(&s.o), None);
    }

    #[test]
    fn a_write_falls_back_to_the_old_store() {
        let s = stores();
        s.m.set_error(failure());
        s.set_secret(b"new").unwrap();
        assert_eq!(held(&s.m), None);
        assert_eq!(held(&s.o).as_deref(), Some(&b"new"[..]));
    }

    #[test]
    fn a_write_the_main_store_refuses_isnt_hidden_in_the_old_one() {
        let s = stores();
        s.m.set_error(Error::Invalid("secret".into(), "refused".into()));
        assert!(matches!(s.set_secret(b"new"), Err(Error::Invalid(_, _))));
        assert_eq!(held(&s.m), None);
        assert_eq!(held(&s.o), None);
    }

    #[test]
    fn a_delete_empties_both_stores() {
        let s = stores();
        s.m.set_secret(b"main").unwrap();
        s.o.set_secret(b"old").unwrap();
        s.delete_credential().unwrap();
        assert_eq!(held(&s.m), None);
        assert_eq!(held(&s.o), None);
        assert!(matches!(s.get_secret(), Err(Error::NoEntry)));
    }

    /// Against the system's real stores (not any account), run one by one by full path in a
    /// Linux session; see each test for the environment it expects.
    #[cfg(target_os = "linux")]
    mod linux_store {
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

        use keyring::credential::CredentialApi;
        use keyring::keyutils::KeyutilsCredential;
        use keyring::secret_service::SsCredential;
        use keyring::{Entry, Error};

        const SERVICE_VAR: &str = "OE_KEYSTORE_TEST_SERVICE";
        const USER_VAR: &str = "OE_KEYSTORE_TEST_USER";
        const SECRET_VAR: &str = "OE_KEYSTORE_TEST_SECRET";

        fn unique_service() -> String {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            format!("OpenExplorer keystore test {}-{nanos}", std::process::id())
        }

        /// `OE_KEYSTORE_BASELINE=1`: the store main had before (the kernel keyring alone), to
        /// see the tests fail without the change.
        fn baseline() -> bool {
            std::env::var("OE_KEYSTORE_BASELINE").is_ok_and(|v| v == "1")
        }

        fn use_store() {
            if baseline() {
                keyring::set_default_credential_builder(keyring::keyutils::default_credential_builder());
            } else {
                super::super::install();
            }
        }

        fn secret_service(service: &str, user: &str) -> SsCredential {
            SsCredential::new_with_target(None, service, user).unwrap()
        }

        fn keyutils(service: &str, user: &str) -> KeyutilsCredential {
            KeyutilsCredential::new_with_target(None, service, user).unwrap()
        }

        /// Whether the kernel keyring lacks the key; a key just deleted may still turn up for a
        /// few milliseconds in the process that deleted it.
        fn keyutils_gone(service: &str, user: &str) -> bool {
            for _ in 0..100 {
                if matches!(keyutils(service, user).get_secret(), Err(Error::NoEntry)) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }

        /// Deletes the test's secret from both stores, also when the test fails.
        struct Cleanup {
            service: String,
            user: String,
        }

        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Ok(c) = SsCredential::new_with_target(None, &self.service, &self.user) {
                    let _ = c.delete_credential();
                }
                if let Ok(c) = KeyutilsCredential::new_with_target(None, &self.service, &self.user) {
                    let _ = c.delete_credential();
                }
            }
        }

        /// Needs a running, unlocked Secret Service and the `keyctl` program. The secret is
        /// read back by this test binary in a new kernel session keyring, the way the app after
        /// a reboot finds it.
        #[test]
        #[ignore]
        fn survives_a_fresh_session() {
            let service = unique_service();
            let user = "survives";
            let secret = format!("secret for {service}");
            let _cleanup = Cleanup { service: service.clone(), user: user.into() };
            use_store();
            Entry::new(&service, user).unwrap().set_password(&secret).unwrap();

            let exe = std::env::current_exe().unwrap();
            let out = std::process::Command::new("keyctl")
                .args(["session", "-"])
                .arg(&exe)
                .args(["--exact", "keystore::tests::linux_store::fresh_session_child", "--ignored", "--nocapture"])
                .env(SERVICE_VAR, &service)
                .env(USER_VAR, user)
                .env(SECRET_VAR, &secret)
                .output()
                .expect("keyctl runs");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            eprintln!("child stdout:\n{stdout}\nchild stderr:\n{stderr}");
            assert!(out.status.success() && stdout.contains("test result: ok. 1 passed"), "the fresh session didn't read the secret");

            if !baseline() {
                assert_eq!(secret_service(&service, user).get_password().unwrap(), secret);
                assert!(keyutils_gone(&service, user), "the kernel keyring still holds the secret");
            }
        }

        /// The half of `survives_a_fresh_session` that runs in the new session; on its own,
        /// without the variables, it does nothing.
        #[test]
        #[ignore]
        fn fresh_session_child() {
            let (Ok(service), Ok(user), Ok(secret)) = (std::env::var(SERVICE_VAR), std::env::var(USER_VAR), std::env::var(SECRET_VAR)) else {
                return;
            };
            use_store();
            let read = Entry::new(&service, &user).unwrap().get_password();
            assert_eq!(read.ok().as_deref(), Some(secret.as_str()), "the secret isn't there in a new session");
        }

        /// Needs a running, unlocked Secret Service.
        #[test]
        #[ignore]
        fn moves_old_keyutils_secret() {
            let service = unique_service();
            let user = "moves";
            let secret = format!("secret for {service}");
            let _cleanup = Cleanup { service: service.clone(), user: user.into() };
            keyutils(&service, user).set_password(&secret).unwrap();

            super::super::install();
            let entry = Entry::new(&service, user).unwrap();
            assert_eq!(entry.get_password().unwrap(), secret);
            assert_eq!(secret_service(&service, user).get_password().unwrap(), secret);
            assert!(keyutils_gone(&service, user), "the kernel keyring still holds the secret");

            entry.delete_credential().unwrap();
            assert!(matches!(secret_service(&service, user).get_password(), Err(Error::NoEntry)));
            assert!(keyutils_gone(&service, user));
        }

        /// Runs with or without a Secret Service. `OE_EXPECT_STORE=keyutils` or
        /// `secret-service` checks which store the write reached.
        #[test]
        #[ignore]
        fn works_without_secret_service() {
            let service = unique_service();
            let user = "works";
            let secret = format!("secret for {service}");
            let _cleanup = Cleanup { service: service.clone(), user: user.into() };
            super::super::install();
            let entry = Entry::new(&service, user).unwrap();
            entry.set_password(&secret).unwrap();
            match std::env::var("OE_EXPECT_STORE").as_deref() {
                Ok("keyutils") => assert_eq!(keyutils(&service, user).get_password().unwrap(), secret),
                Ok("secret-service") => {
                    assert_eq!(secret_service(&service, user).get_password().unwrap(), secret);
                    assert!(keyutils_gone(&service, user), "the kernel keyring still holds the secret");
                }
                _ => {}
            }

            let start = Instant::now();
            let read = entry.get_password();
            eprintln!("one read took {:?}", start.elapsed());
            assert_eq!(read.unwrap(), secret);
            entry.delete_credential().unwrap();
        }
    }
}
