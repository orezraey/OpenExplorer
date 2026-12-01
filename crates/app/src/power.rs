//! The system sleeping, waking and locking the screen, as Rune tells them (`App::on_power`).
//!
//! Asleep, the connections the app keeps may end without a word: a router forgets them, the
//! server or Telegram closes them. After a wake a request on one would wait for a network
//! timeout, a minute or more, so the waking makes them anew: the servers' idle connections
//! close (and those out close as their job gives them back), and each open Telegram account
//! checks its own, making again those that don't answer. The cloud folders on screen are asked
//! what changed a few seconds later, once the network is back.
//!
//! While the screen is locked, the checks that only matter to someone looking at the window
//! (B2's folders, Telegram's accounts) pause, as they do while another window is in front.

use std::time::Duration;

use rune::{PowerEvent, Tx};

use crate::State;

/// How long after a wake the folders on screen are asked what changed: the network takes a
/// few seconds to come back (Wi-Fi joining, an address), and asked before it, they'd fail and
/// wait a minute or two before trying again.
pub const CATCH_UP: f64 = 8.0;

#[derive(Default)]
pub struct Power {
    /// The screen is locked.
    pub locked: bool,
    /// A wake since the last sleep made the connections anew already: a second one (an
    /// automatic wake, then the user's) leaves what the first made.
    reconnected: bool,
    /// A wake not caught up on yet: the next frame, which knows the clock, sets when.
    woke: bool,
    /// When the folders on screen are asked what changed (app clock).
    catch_up: Option<f64>,
}

/// What the system said happened. Nothing here waits on the network: closing and asking go on
/// threads of their own.
pub fn event(s: &mut State, event: PowerEvent, tx: &mut Tx) {
    match event {
        PowerEvent::WillSleep => s.power.reconnected = false,
        PowerEvent::DidWake { .. } => {
            if !std::mem::replace(&mut s.power.reconnected, true) {
                s.servers.pool.woke();
                openexplorer_telegram::reconnect_all();
                openexplorer_dropbox::woke();
            }
            s.power.woke = true;
            tx.wake_after(Duration::ZERO);
        }
        PowerEvent::ScreenLocked => lock(s, true, tx),
        PowerEvent::ScreenUnlocked => lock(s, false, tx),
        _ => {}
    }
}

fn lock(s: &mut State, locked: bool, tx: &mut Tx) {
    s.power.locked = locked;
    crate::accounts::screen_lock(s, locked, tx);
}

/// Each frame: after a wake, the accounts on screen are asked what changed [`CATCH_UP`]
/// seconds on, sooner than their turn would come. When the next frame is wanted for that.
pub fn poll(s: &mut State, now: f64) -> Option<f64> {
    if std::mem::take(&mut s.power.woke) {
        let at = now + CATCH_UP;
        s.power.catch_up = Some(at);
        crate::watch::catch_up(s, at);
        crate::accounts::catch_up(s, at);
    }
    let at = s.power.catch_up?;
    if now < at {
        return Some(at);
    }
    s.power.catch_up = None;
    // Dropbox's longpoll out across the sleep may be waiting on a dead connection, and the next
    // can't start before it ends: its folders on screen are read again instead.
    crate::dropbox::caught_up(s);
    None
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use openexplorer_telegram::fake::Fake;
    use rune::PowerEvent::{DidWake, ScreenLocked, ScreenUnlocked, WillSleep};

    use super::*;

    fn tell(s: &mut State, e: PowerEvent) {
        event(s, e, &mut Tx::default());
    }

    /// Each wake after a sleep makes the connections anew once: an automatic wake and then the
    /// user's, or a wake the system never said a sleep came before, count as one.
    #[test]
    fn a_wake_makes_the_connections_anew_once_per_sleep() {
        let fake = Arc::new(Fake::new());
        openexplorer_telegram::open::adopt(7021, Arc::new(openexplorer_telegram::Account::open(7021, "Ana", Box::new(fake.clone()), None)));
        let mut s = crate::init();
        // Telegram's accounts are the whole process's: other tests waking count there too.
        let telegram = || fake.reconnects.load(Ordering::SeqCst);
        // A wake with no sleep heard of first.
        tell(&mut s, DidWake { user: false });
        assert_eq!(s.servers.pool.wakes(), 1);
        assert!(telegram() >= 1);
        tell(&mut s, DidWake { user: true });
        assert_eq!(s.servers.pool.wakes(), 1, "the user's wake after the automatic one");
        tell(&mut s, WillSleep);
        assert_eq!(s.servers.pool.wakes(), 1, "nothing on going to sleep");
        let before = telegram();
        tell(&mut s, DidWake { user: true });
        assert_eq!(s.servers.pool.wakes(), 2);
        assert!(telegram() > before);
        // The screen lock is no sleep.
        tell(&mut s, ScreenLocked);
        tell(&mut s, ScreenUnlocked);
        assert_eq!(s.servers.pool.wakes(), 2);
    }

    /// After a wake the folders on screen catch up a few seconds on, the frame waking for it;
    /// another wake meanwhile moves the time on, once.
    #[test]
    fn the_folders_catch_up_a_few_seconds_after_a_wake() {
        let mut s = crate::init();
        assert_eq!(poll(&mut s, 100.0), None, "nothing to catch up on");
        tell(&mut s, DidWake { user: true });
        assert_eq!(poll(&mut s, 100.0), Some(100.0 + CATCH_UP));
        assert_eq!(poll(&mut s, 101.0), Some(100.0 + CATCH_UP));
        tell(&mut s, DidWake { user: true });
        assert_eq!(poll(&mut s, 102.0), Some(102.0 + CATCH_UP));
        assert_eq!(poll(&mut s, 102.0 + CATCH_UP), None);
        assert_eq!(poll(&mut s, 200.0), None, "once");
    }

    /// The screen locked and unlocked is kept, for the accounts that pause meanwhile.
    #[test]
    fn the_screen_lock_is_kept() {
        let mut s = crate::init();
        tell(&mut s, ScreenLocked);
        assert!(s.power.locked);
        tell(&mut s, ScreenUnlocked);
        assert!(!s.power.locked);
    }

    /// The main window's hook (`App::on_power`) hands what the system says to this module; what
    /// comes before the window's state is made waits for its first frame.
    #[test]
    fn the_main_windows_hook_reaches_the_state_also_before_it_is_made() {
        let mut s = crate::init();
        crate::main_power(&mut s, ScreenLocked, &mut Tx::default());
        assert!(s.power.locked);
        let mut early = State::placeholder();
        crate::main_power(&mut early, ScreenUnlocked, &mut Tx::default());
        crate::main_power(&mut early, DidWake { user: true }, &mut Tx::default());
        assert!(s.power.locked && !early.power.locked);
        crate::poll(&mut s, 50.0, &mut Tx::default());
        assert!(!s.power.locked, "unlocked at the first frame");
        assert_eq!(s.power.catch_up, Some(50.0 + CATCH_UP), "and catching up on the wake");
    }
}
