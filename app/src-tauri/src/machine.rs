//! Decides when the window is shown or hidden. It knows nothing of GTK or Tauri: it is
//! told what happened and when, and answers with what to do. That keeps the tricky
//! timing rules testable.
//!
//! Three things go wrong with a launcher that hides when it loses focus:
//! - the window system may report a focus loss while the window is still being shown;
//! - a key that toggles the launcher can take focus away before the toggle arrives, so the
//!   toggle would open the window again right after it closed;
//! - the page may not be loaded yet when the first show is asked for.

use std::time::Duration;

/// A focus loss this soon after showing, before focus was ever gained, is spurious.
pub const SHOW_FOCUS_GRACE: Duration = Duration::from_millis(400);
/// A focus loss this soon after focus was gained is spurious too.
pub const FOCUS_SETTLE: Duration = Duration::from_millis(50);
/// A toggle this soon after a focus loss hid the window is the same key press that took
/// the focus away, so it means "close", and the window stays closed.
pub const TOGGLE_AFTER_FOCUS_LOSS: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Toggle,
    Show,
    Hide,
    FocusGained,
    FocusLost,
    /// The page has loaded and can be shown.
    PageReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    /// Show the window and focus it. Also sent when it is shown already, to raise it.
    Show,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hidden {
        /// When a focus loss hid the window, if one did.
        by_focus_loss: Option<Duration>,
    },
    /// Shown was asked for before the page was ready.
    Waiting,
    Shown {
        since: Duration,
        focused_at: Option<Duration>,
    },
}

#[derive(Debug)]
pub struct Machine {
    phase: Phase,
    ready: bool,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub fn new() -> Self {
        Self {
            phase: Phase::Hidden {
                by_focus_loss: None,
            },
            ready: false,
        }
    }

    /// Whether the window is shown, or will be as soon as the page is ready.
    pub fn visible(&self) -> bool {
        !matches!(self.phase, Phase::Hidden { .. })
    }

    /// `now` is the time since the program started, and must not go backwards.
    pub fn step(&mut self, input: Input, now: Duration) -> Action {
        match input {
            Input::PageReady => {
                self.ready = true;
                if self.phase == Phase::Waiting {
                    self.shown(now)
                } else {
                    Action::None
                }
            }
            Input::Show => self.open(now),
            Input::Toggle => match self.phase {
                Phase::Shown { .. } | Phase::Waiting => self.close(),
                Phase::Hidden {
                    by_focus_loss: Some(at),
                } if now.saturating_sub(at) < TOGGLE_AFTER_FOCUS_LOSS => {
                    // Closing was already done by the focus loss. Forget it, so that the
                    // next toggle opens the window.
                    self.phase = Phase::Hidden {
                        by_focus_loss: None,
                    };
                    Action::None
                }
                Phase::Hidden { .. } => self.open(now),
            },
            Input::Hide => self.close(),
            Input::FocusGained => {
                if let Phase::Shown {
                    since,
                    focused_at: None,
                } = self.phase
                {
                    self.phase = Phase::Shown {
                        since,
                        focused_at: Some(now),
                    };
                }
                Action::None
            }
            Input::FocusLost => {
                let Phase::Shown { since, focused_at } = self.phase else {
                    return Action::None;
                };
                let spurious = match focused_at {
                    None => now.saturating_sub(since) < SHOW_FOCUS_GRACE,
                    Some(gained) => now.saturating_sub(gained) < FOCUS_SETTLE,
                };
                if spurious {
                    return Action::None;
                }
                self.phase = Phase::Hidden {
                    by_focus_loss: Some(now),
                };
                Action::Hide
            }
        }
    }

    fn open(&mut self, now: Duration) -> Action {
        match self.phase {
            Phase::Shown { .. } => Action::Show,
            _ if !self.ready => {
                self.phase = Phase::Waiting;
                Action::None
            }
            _ => self.shown(now),
        }
    }

    fn shown(&mut self, now: Duration) -> Action {
        self.phase = Phase::Shown {
            since: now,
            focused_at: None,
        };
        Action::Show
    }

    fn close(&mut self) -> Action {
        let was_shown = matches!(self.phase, Phase::Shown { .. });
        self.phase = Phase::Hidden {
            by_focus_loss: None,
        };
        if was_shown {
            Action::Hide
        } else {
            Action::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn ready() -> Machine {
        let mut m = Machine::new();
        m.step(Input::PageReady, ms(0));
        m
    }

    /// A launcher that is shown and focused at time 1000.
    fn focused() -> Machine {
        let mut m = ready();
        assert_eq!(m.step(Input::Show, ms(900)), Action::Show);
        m.step(Input::FocusGained, ms(1000));
        m
    }

    #[test]
    fn toggle_shows_then_hides() {
        let mut m = ready();
        assert!(!m.visible());
        assert_eq!(m.step(Input::Toggle, ms(10)), Action::Show);
        assert!(m.visible());
        assert_eq!(m.step(Input::Toggle, ms(5000)), Action::Hide);
        assert!(!m.visible());
        assert_eq!(m.step(Input::Toggle, ms(6000)), Action::Show);
    }

    #[test]
    fn show_and_hide_are_not_toggles() {
        let mut m = ready();
        assert_eq!(m.step(Input::Hide, ms(1)), Action::None);
        assert_eq!(m.step(Input::Show, ms(2)), Action::Show);
        // Asking again raises the window, and does not hide it.
        assert_eq!(m.step(Input::Show, ms(3)), Action::Show);
        assert!(m.visible());
        assert_eq!(m.step(Input::Hide, ms(4)), Action::Hide);
        assert_eq!(m.step(Input::Hide, ms(5)), Action::None);
    }

    #[test]
    fn a_show_before_the_page_is_ready_waits_for_it() {
        let mut m = Machine::new();
        assert_eq!(m.step(Input::Show, ms(1)), Action::None);
        assert!(m.visible());
        assert_eq!(m.step(Input::PageReady, ms(50)), Action::Show);
        assert!(m.visible());
    }

    #[test]
    fn a_toggle_while_waiting_cancels_the_show() {
        let mut m = Machine::new();
        m.step(Input::Toggle, ms(1));
        assert_eq!(m.step(Input::Toggle, ms(2)), Action::None);
        assert!(!m.visible());
        assert_eq!(m.step(Input::PageReady, ms(50)), Action::None);
        assert!(!m.visible());
    }

    #[test]
    fn a_focus_loss_while_showing_is_ignored() {
        let mut m = ready();
        m.step(Input::Show, ms(1000));
        assert_eq!(m.step(Input::FocusLost, ms(1010)), Action::None);
        m.step(Input::FocusGained, ms(1030));
        assert!(m.visible());
    }

    #[test]
    fn a_focus_loss_right_after_gaining_focus_is_ignored() {
        let mut m = focused();
        assert_eq!(m.step(Input::FocusLost, ms(1020)), Action::None);
        m.step(Input::FocusGained, ms(1030));
        assert!(m.visible());
    }

    #[test]
    fn losing_focus_later_hides() {
        let mut m = focused();
        assert_eq!(m.step(Input::FocusLost, ms(4000)), Action::Hide);
        assert!(!m.visible());
        assert_eq!(m.step(Input::FocusLost, ms(4001)), Action::None);
    }

    #[test]
    fn a_window_that_never_got_focus_hides_when_it_is_told_it_lost_it_much_later() {
        let mut m = ready();
        m.step(Input::Show, ms(1000));
        assert_eq!(
            m.step(Input::FocusLost, ms(1000) + SHOW_FOCUS_GRACE),
            Action::Hide
        );
    }

    #[test]
    fn a_toggle_just_after_a_focus_loss_does_not_reopen() {
        let mut m = focused();
        assert_eq!(m.step(Input::FocusLost, ms(4000)), Action::Hide);
        assert_eq!(m.step(Input::Toggle, ms(4050)), Action::None);
        assert!(!m.visible());
        // Only that one toggle is swallowed.
        assert_eq!(m.step(Input::Toggle, ms(4100)), Action::Show);
    }

    #[test]
    fn a_toggle_long_after_a_focus_loss_opens() {
        let mut m = focused();
        m.step(Input::FocusLost, ms(4000));
        assert_eq!(
            m.step(Input::Toggle, ms(4000) + TOGGLE_AFTER_FOCUS_LOSS),
            Action::Show
        );
    }

    #[test]
    fn an_explicit_show_just_after_a_focus_loss_opens() {
        // A second launcher asks to show; that is no toggle.
        let mut m = focused();
        m.step(Input::FocusLost, ms(4000));
        assert_eq!(m.step(Input::Show, ms(4010)), Action::Show);
    }

    #[test]
    fn a_toggle_after_a_hide_command_opens_at_once() {
        let mut m = focused();
        m.step(Input::Hide, ms(2000));
        assert_eq!(m.step(Input::Toggle, ms(2001)), Action::Show);
    }

    #[test]
    fn focus_events_while_hidden_do_nothing() {
        let mut m = ready();
        assert_eq!(m.step(Input::FocusGained, ms(1)), Action::None);
        assert_eq!(m.step(Input::FocusLost, ms(2)), Action::None);
        assert!(!m.visible());
    }

    #[test]
    fn a_time_that_goes_back_does_not_panic() {
        let mut m = focused();
        assert_eq!(m.step(Input::FocusLost, ms(10)), Action::None);
    }
}
