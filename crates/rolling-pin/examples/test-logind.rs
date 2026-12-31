//! Private logind fixture for native tests; never connects to the host system bus.

#[cfg(not(windows))]
fn main() {
    fixture::run();
}

#[cfg(windows)]
fn main() {
    eprintln!("The private logind fixture requires a Linux session bus.");
    std::process::exit(1);
}

#[cfg(not(windows))]
mod fixture {
    use std::{
        io::{self, BufRead, Write},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    use zbus::zvariant::{OwnedFd, OwnedObjectPath};
    const MANAGER: &str = "/org/freedesktop/login1";
    const USER: &str = "/org/freedesktop/login1/user/_test";
    const SESSION: &str = "/org/freedesktop/login1/session/_test";
    struct Manager {
        user: OwnedObjectPath,
        inhibitor: std::fs::File,
    }
    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Manager {
        fn get_user(&self, uid: u32) -> OwnedObjectPath {
            let _ = uid;
            self.user.clone()
        }
        fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> OwnedFd {
            let _ = (what, who, why, mode);
            std::os::fd::OwnedFd::from(self.inhibitor.try_clone().unwrap()).into()
        }
    }
    struct User(OwnedObjectPath);
    #[zbus::interface(name = "org.freedesktop.login1.User")]
    impl User {
        #[zbus(property)]
        fn display(&self) -> (String, OwnedObjectPath) {
            ("test".into(), self.0.clone())
        }
    }
    struct Session(Arc<AtomicBool>);
    #[zbus::interface(name = "org.freedesktop.login1.Session")]
    impl Session {
        #[zbus(property)]
        fn locked_hint(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
    }
    pub(super) fn run() {
        let address =
            std::env::var("ROLLING_PIN_TEST_BUS").expect("explicit private test bus required");
        assert!(
            address.starts_with("unix:path=/tmp/"),
            "only an owned /tmp bus is supported"
        );
        let locked = Arc::new(AtomicBool::new(false));
        let connection = async_io::block_on(async {
            zbus::connection::Builder::address(address.as_str())
                .unwrap()
                .name("org.freedesktop.login1")
                .unwrap()
                .serve_at(
                    MANAGER,
                    Manager {
                        user: USER.try_into().unwrap(),
                        inhibitor: std::fs::File::open("/dev/null").unwrap(),
                    },
                )
                .unwrap()
                .serve_at(USER, User(SESSION.try_into().unwrap()))
                .unwrap()
                .serve_at(SESSION, Session(Arc::clone(&locked)))
                .unwrap()
                .build()
                .await
                .unwrap()
        });
        println!("ready");
        io::stdout().flush().unwrap();
        for line in io::stdin().lock().lines() {
            let line = line.unwrap();
            async_io::block_on(async {
                match line.as_str() {
                    "lock" | "unlock" => {
                        let lock = line == "lock";
                        locked.store(lock, Ordering::Release);
                        connection
                            .emit_signal(
                                None::<&str>,
                                SESSION,
                                "org.freedesktop.login1.Session",
                                if lock { "Lock" } else { "Unlock" },
                                &(),
                            )
                            .await
                            .unwrap();
                    }
                    "sleep" | "resume" => {
                        connection
                            .emit_signal(
                                None::<&str>,
                                MANAGER,
                                "org.freedesktop.login1.Manager",
                                "PrepareForSleep",
                                &(line == "sleep"),
                            )
                            .await
                            .unwrap();
                    }
                    _ => panic!("unknown fixture command"),
                }
            });
            println!("ok");
            io::stdout().flush().unwrap();
        }
    }
}
