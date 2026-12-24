use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use fastrand::Rng;

use crate::backend::{Inject, Observe};
use crate::clock::{Clock, Time};
use crate::gate::{Button, ButtonEvent, Direction, KeyBursting, Source};
use crate::jitter::{Cycle, Grid, HUMAN_JITTER, MIN_PHASE, RATE_SPREAD, Rate};
use crate::settings::{Apps, Settings};

/// The floor on how long an injection may go unechoed before the observation
/// counts as dead (D8); the timeout is this or twice the interval.
const MIN_LIVENESS_TIMEOUT: Duration = Duration::from_millis(250);
/// How often the observation is replaced while enabled and idle (D8).
const IDLE_REINSTALL_PERIOD: Duration = Duration::from_secs(60);
/// How long shutdown waits for a final tagged down to echo (D7).
const QUIT_GRACE: Duration = Duration::from_millis(100);

/// How long after a down is sent a release can still overtake it. Generous:
/// the overtaking was seen on a CI runner, and its length wasn't measured.
const REORDER_WINDOW: Duration = Duration::from_millis(20);

/// What the scheduler thread's queue carries.
#[derive(Debug)]
pub(crate) enum Input {
    Observed(ButtonEvent),
    Interrupted(Button),
    SetEnabled(bool),
    ToggleEnabled,
    SetSettings(Settings),
    Shutdown,
}

/// Changes the app shows the user, reported to the owner's status callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Enabled,
    Disabled,
    /// A burst did not start, or ended, because the window it would click
    /// into, one of the chosen apps, can't be injected into (R16).
    TargetNotInjectable(Button),
}

/// When the scheduler thread next needs to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wake {
    At(Time),
    OnInput,
    Exit,
}

enum Track {
    /// Not held, as far as the scheduler knows.
    Idle,
    /// Held, waiting out the activation delay, with the settings in force at
    /// the press.
    Pending {
        delay_ends: Time,
        settings: Settings,
    },
    /// Held with no burst running, until the physical up.
    Held,
    Burst(Burst),
    /// Shutting down. Waits for an up still in flight to echo before
    /// injecting the final down, then for that down to echo.
    Closing {
        awaiting: Direction,
    },
}

struct Burst {
    grid: Grid,
    cycle: Cycle,
    /// Which of `cycle`'s injections goes out next.
    next: Direction,
    /// The injection that has not yet echoed through the gate. While it is
    /// set, nothing else is injected for this button (D8's lockstep).
    in_flight: Option<InFlight>,
    liveness_timeout: Duration,
}

#[derive(Clone, Copy)]
struct InFlight {
    direction: Direction,
    sent: Time,
}

impl Burst {
    fn new(start: Time, settings: &Settings, mut rng: Rng) -> Burst {
        let interval = settings.interval();
        let (rate, jitter) = if settings.jitter() {
            let rate = Rate::drifting(start, settings.cps(), RATE_SPREAD, &mut rng);
            (rate, HUMAN_JITTER)
        } else {
            (Rate::Fixed(interval), 0.0)
        };
        let mut grid = Grid::new(start, rate, jitter, rng);
        let cycle = grid.next_cycle();
        Burst {
            grid,
            cycle,
            next: Direction::Up,
            in_flight: None,
            liveness_timeout: MIN_LIVENESS_TIMEOUT.max(interval * 2),
        }
    }

    fn liveness_expiry(&self) -> Option<Time> {
        self.in_flight.map(|f| f.sent + self.liveness_timeout)
    }

    fn echoed(&mut self, direction: Direction, now: Time) {
        let Some(echoed) = self.in_flight.filter(|f| f.direction == direction) else {
            return;
        };
        self.in_flight = None;
        if direction == Direction::Down {
            // An up whose deadline passed while this down was unechoed is
            // dropped with its whole cycle, not caught up (D8). So is one that
            // would follow a late down by less than D5's floor.
            let earliest_up = now.max(echoed.sent + MIN_PHASE);
            self.cycle = self.grid.next_cycle();
            while self.cycle.up < earliest_up {
                self.cycle = self.grid.next_cycle();
            }
        }
    }
}

/// Owns click timing (D4, D5, D8) and calls the backend to inject. It runs on
/// its own thread, fed by the button gate and the [`Controller`](crate::Controller)
/// through one queue, and reads the time only through the `now` it is handed,
/// so tests drive it on a fake clock.
pub(crate) struct Scheduler<B> {
    backend: B,
    settings: Settings,
    enabled: bool,
    tracks: [Track; Button::COUNT],
    rng: Rng,
    key_bursting: KeyBursting,
    /// When the key's last injection went out, if that was a down. It outlives
    /// the burst, which can end just before the release.
    key_down_sent: Option<Time>,
    last_reinstall: Time,
    quit_by: Option<Time>,
    on_status: Box<dyn FnMut(Status) + Send>,
}

impl<B: Observe + Inject> Scheduler<B> {
    pub(crate) fn new(
        mut backend: B,
        settings: Settings,
        rng: Rng,
        key_bursting: KeyBursting,
        on_status: Box<dyn FnMut(Status) + Send>,
    ) -> Scheduler<B> {
        backend.watch_key(settings.buttons().key());
        Scheduler {
            backend,
            settings,
            enabled: false,
            tracks: [const { Track::Idle }; Button::COUNT],
            rng,
            key_bursting,
            key_down_sent: None,
            last_reinstall: Time::ZERO,
            quit_by: None,
            on_status,
        }
    }

    pub(crate) fn run(mut self, inbox: Receiver<Input>, clock: &dyn Clock) {
        loop {
            match self.turn(&inbox, clock.now()) {
                Wake::At(deadline) => clock.wait_until(Some(deadline)),
                Wake::OnInput => clock.wait_until(None),
                Wake::Exit => return,
            }
        }
    }

    /// Handles everything queued, injects whatever is due at `now`, and says
    /// when to run next.
    pub(crate) fn turn(&mut self, inbox: &Receiver<Input>, now: Time) -> Wake {
        loop {
            match inbox.try_recv() {
                Ok(input) => self.handle(input, now),
                Err(TryRecvError::Empty) => break,
                // The gate and every controller are gone, so no release can
                // ever arrive to end a burst.
                Err(TryRecvError::Disconnected) => return Wake::Exit,
            }
        }
        let wake = self.poll(now);
        let key = &self.tracks[Button::Key.index()];
        self.key_bursting.set(matches!(key, Track::Burst(_)));
        wake
    }

    fn handle(&mut self, input: Input, now: Time) {
        match input {
            Input::Observed(event) => self.observed(event, now),
            Input::Interrupted(button) => {
                let track = &mut self.tracks[button.index()];
                if matches!(track, Track::Burst(_) | Track::Pending { .. }) {
                    *track = Track::Held;
                }
            }
            Input::SetEnabled(enabled) => self.set_enabled(enabled, now),
            Input::ToggleEnabled => self.set_enabled(!self.enabled, now),
            Input::SetSettings(settings) => self.set_settings(settings),
            Input::Shutdown => self.begin_quit(now),
        }
    }

    fn observed(&mut self, event: ButtonEvent, now: Time) {
        let track = &mut self.tracks[event.button.index()];
        match (event.source, event.direction) {
            (Source::Physical, Direction::Down) if self.quit_by.is_none() => {
                *track = if self.settings.buttons().includes(event.button) {
                    Track::Pending {
                        delay_ends: now + self.settings.activation_delay(),
                        settings: self.settings.clone(),
                    }
                } else {
                    Track::Held
                };
            }
            (Source::Physical, Direction::Down) => {}
            (Source::Physical, Direction::Up) => {
                *track = Track::Idle;
                // Windows can deliver events from different threads in another
                // order than the gate saw. This thread sent the down, so its
                // up can only come after that. Not for the mouse, where a
                // second right up could open a second menu.
                if event.button == Button::Key
                    && let Some(sent) = self.key_down_sent.take()
                    && now <= sent + REORDER_WINDOW
                {
                    self.backend.inject(Button::Key, Direction::Up);
                }
            }
            (Source::Tagged, direction) => match track {
                Track::Burst(burst) => burst.echoed(direction, now),
                Track::Closing { awaiting } if *awaiting == direction => {
                    if direction == Direction::Up {
                        self.backend.inject(event.button, Direction::Down);
                        *awaiting = Direction::Down;
                    } else {
                        *track = Track::Idle;
                    }
                }
                _ => {}
            },
        }
    }

    fn set_settings(&mut self, settings: Settings) {
        let key = settings.buttons().key();
        if key != self.settings.buttons().key() {
            let track = &mut self.tracks[Button::Key.index()];
            // The old key's release is about to go unobserved, so a down
            // still in flight must not be the last thing applications get.
            if matches!(track, Track::Burst(_)) {
                self.backend.inject(Button::Key, Direction::Up);
            }
            *track = Track::Idle;
            self.key_down_sent = None;
            self.backend.watch_key(key);
        }
        self.settings = settings;
    }

    fn set_enabled(&mut self, enabled: bool, now: Time) {
        if enabled == self.enabled || self.quit_by.is_some() {
            return;
        }
        self.enabled = enabled;
        // A press that spans the change starts no burst. Disabling stops
        // bursts at once (R2); enabling leaves a press already held alone,
        // because the reinstall below could lose its release.
        for track in &mut self.tracks {
            if matches!(track, Track::Burst(_) | Track::Pending { .. }) {
                *track = Track::Held;
            }
        }
        if enabled {
            self.reinstall(now);
            (self.on_status)(Status::Enabled);
        } else {
            (self.on_status)(Status::Disabled);
        }
    }

    /// Leaves every running burst logically down, so the physical up that
    /// follows the app's unhook still closes it (D7).
    fn begin_quit(&mut self, now: Time) {
        if self.quit_by.is_some() {
            return;
        }
        self.quit_by = Some(now + QUIT_GRACE);
        for button in Button::ALL {
            let track = &mut self.tracks[button.index()];
            let closing = match track {
                Track::Burst(burst) => match (burst.in_flight, burst.next) {
                    // Lockstep holds here too: the down waits for the up's
                    // echo, so a dead observation gets no down it can't close.
                    (Some(f), _) => Some(f.direction),
                    (None, Direction::Down) => {
                        self.backend.inject(button, Direction::Down);
                        Some(Direction::Down)
                    }
                    (None, Direction::Up) => None,
                },
                _ => None,
            };
            if let Some(awaiting) = closing {
                *track = Track::Closing { awaiting };
            } else if matches!(track, Track::Burst(_) | Track::Pending { .. }) {
                *track = Track::Held;
            }
        }
    }

    fn poll(&mut self, now: Time) -> Wake {
        if let Some(quit_by) = self.quit_by {
            let closing = self
                .tracks
                .iter()
                .any(|t| matches!(t, Track::Closing { .. }));
            return if closing && now < quit_by {
                Wake::At(quit_by)
            } else {
                Wake::Exit
            };
        }
        let expired = self.tracks.iter().any(|t| match t {
            Track::Burst(burst) => burst.liveness_expiry().is_some_and(|e| now >= e),
            _ => false,
        });
        if expired {
            self.observation_died(now);
        }
        let mut wake = None;
        for button in Button::ALL {
            wake = earliest(wake, self.poll_track(button, now));
        }
        // Held counts as idle: its release may have been lost to a dead
        // observation, and only a reinstall would recover from that.
        let idle = self
            .tracks
            .iter()
            .all(|t| matches!(t, Track::Idle | Track::Held));
        if self.enabled && idle {
            if now >= self.last_reinstall + IDLE_REINSTALL_PERIOD {
                self.reinstall(now);
            }
            wake = earliest(wake, Some(self.last_reinstall + IDLE_REINSTALL_PERIOD));
        }
        wake.map_or(Wake::OnInput, Wake::At)
    }

    /// Advances one button's track to `now` and returns when it next needs
    /// attention.
    fn poll_track(&mut self, button: Button, now: Time) -> Option<Time> {
        let track = &mut self.tracks[button.index()];
        match track {
            Track::Idle | Track::Held | Track::Closing { .. } => None,
            Track::Pending {
                delay_ends,
                settings,
            } => {
                let start = *delay_ends;
                if now < start {
                    return Some(start);
                }
                if !self.enabled {
                    *track = Track::Held;
                    return None;
                }
                // The current settings' apps, not the press's: removing an
                // app stops it bursting from then on, as the check before
                // each up does.
                if let Some(refusal) = refusal(&mut self.backend, button, self.settings.apps()) {
                    *track = Track::Held;
                    refusal.report(button, &mut self.on_status);
                    return None;
                }
                *track = Track::Burst(Burst::new(start, settings, self.rng.fork()));
                self.poll_track(button, now)
            }
            Track::Burst(burst) => {
                if let Some(expiry) = burst.liveness_expiry() {
                    return Some(expiry);
                }
                let due = match burst.next {
                    Direction::Up => burst.cycle.up,
                    Direction::Down => burst.cycle.down,
                };
                if now < due {
                    return Some(due);
                }
                if burst.next == Direction::Up
                    && let Some(refusal) = refusal(&mut self.backend, button, self.settings.apps())
                {
                    // The last injection was a down, so the physical up ends
                    // the burst cleanly.
                    *track = Track::Held;
                    refusal.report(button, &mut self.on_status);
                    return None;
                }
                let direction = burst.next;
                self.backend.inject(button, direction);
                burst.in_flight = Some(InFlight {
                    direction,
                    sent: now,
                });
                if button == Button::Key {
                    self.key_down_sent = (direction == Direction::Down).then_some(now);
                }
                burst.next = match direction {
                    Direction::Up => Direction::Down,
                    Direction::Down => Direction::Up,
                };
                burst.liveness_expiry()
            }
        }
    }

    /// D8's response to an injection that never echoed: the observation is
    /// dead, so at most one injection per button reached applications unseen.
    /// Leave no button logically down, inject nothing further, and reinstall.
    fn observation_died(&mut self, now: Time) {
        for button in Button::ALL {
            let track = &mut self.tracks[button.index()];
            if let Track::Burst(Burst {
                in_flight:
                    Some(InFlight {
                        direction: Direction::Down,
                        ..
                    }),
                ..
            }) = track
            {
                self.backend.inject(button, Direction::Up);
            }
            // Releases during the outage were never seen, so a track left
            // pending could start a burst on a button nobody holds.
            *track = Track::Idle;
        }
        self.reinstall(now);
    }

    fn reinstall(&mut self, now: Time) {
        self.backend.reinstall();
        self.last_reinstall = now;
    }
}

/// Why a burst may not start, or go on, over `target`.
#[derive(Clone, Copy)]
enum Refusal {
    /// Not one of the chosen apps (R21). That is ordinary use, so it is not
    /// reported, and it is checked first, so an elevated window outside the
    /// chosen apps is not reported either.
    NotChosen,
    /// R16.
    NotInjectable,
}

impl Refusal {
    fn report(self, button: Button, on_status: &mut dyn FnMut(Status)) {
        match self {
            Refusal::NotChosen => {}
            Refusal::NotInjectable => on_status(Status::TargetNotInjectable(button)),
        }
    }
}

/// Reads the target only when some app is chosen: with none, the answer
/// can't depend on it.
fn refusal(backend: &mut impl Inject, button: Button, apps: &Apps) -> Option<Refusal> {
    if apps.is_empty() {
        return Some(Refusal::NotChosen);
    }
    let target = backend.target(button);
    if !target.app.as_deref().is_some_and(|app| apps.contains(app)) {
        Some(Refusal::NotChosen)
    } else if !target.injectable {
        Some(Refusal::NotInjectable)
    } else {
        None
    }
}

fn earliest(a: Option<Time>, b: Option<Time>) -> Option<Time> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
