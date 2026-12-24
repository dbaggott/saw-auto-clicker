use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use crate::clock::Clock;
use crate::scheduler::Input;

/// What the user can hold to auto-click: a mouse button, or the chosen key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    /// The key [`ClickButtons::Key`](crate::ClickButtons::Key) names, without
    /// its modifiers.
    Key,
}

impl Button {
    pub const COUNT: usize = 3;
    pub const ALL: [Button; Button::COUNT] = [Button::Left, Button::Right, Button::Key];

    /// This button's place in [`Button::ALL`].
    pub fn index(self) -> usize {
        match self {
            Button::Left => 0,
            Button::Right => 1,
            Button::Key => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Down,
    Up,
}

/// Where an observed button event came from, as the backend tells by the tag
/// on the app's own injections (D3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// Not the app's own: the user's hand, or another program's injection
    /// such as a remapping driver's (R10).
    Physical,
    /// Injected by this app.
    Tagged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ButtonEvent {
    pub button: Button,
    pub direction: Direction,
    pub source: Source,
}

/// Whether the backend lets an observed event through to applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    Pass,
    Suppress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivered {
    Unknown,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug)]
struct GateState {
    /// The last down or up that passed, which is what applications hold.
    delivered: Delivered,
    /// Whether the physical button has been released since its last press.
    released: bool,
    /// Whether the last event that passed was an injected down.
    injected_down: bool,
    /// Whether the key's physical up passed straight after an injected down,
    /// so applications may get the two in the other order. One more injected
    /// up then passes, to be the last thing they get.
    unsettled: bool,
}

/// Where every button starts. Released, so a tagged event can never pass
/// before the first physical press.
const RELEASED: GateState = GateState {
    delivered: Delivered::Unknown,
    released: true,
    injected_down: false,
    unsettled: false,
};

/// The button gate (D7): decides, for every button event the backend observes,
/// whether applications receive it, so that a burst always ends with exactly
/// one final up (R6).
///
/// The backend's observing thread owns the gate and calls
/// [`ButtonGate::observe`] synchronously inside its callback (D2). Taking
/// `&mut self` keeps every write to gate state on that thread.
pub struct ButtonGate {
    buttons: [GateState; Button::COUNT],
    key_bursting: KeyBursting,
    inbox: Inbox,
}

/// Whether the key's burst is running, as the scheduler last had it, so the
/// gate knows whether injections stand in for the key's own repeats.
#[derive(Clone, Default)]
pub(crate) struct KeyBursting(Arc<AtomicBool>);

impl KeyBursting {
    pub(crate) fn set(&self, bursting: bool) {
        self.0.store(bursting, Ordering::Relaxed);
    }

    fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl ButtonGate {
    pub(crate) fn new(inbox: Inbox, key_bursting: KeyBursting) -> ButtonGate {
        ButtonGate {
            buttons: [RELEASED; Button::COUNT],
            key_bursting,
            inbox,
        }
    }

    /// Applies D7's rules to one event, queues it for the scheduler thread
    /// without blocking, and returns the verdict for the backend to apply.
    ///
    /// A held key repeats its physical down. A repeat is not a press, so it is
    /// not queued, and it reaches applications except while a burst's
    /// injections stand in for it.
    pub fn observe(&mut self, event: ButtonEvent) -> Verdict {
        let state = &mut self.buttons[event.button.index()];
        let key_press = (Button::Key, Source::Physical, Direction::Down);
        if (event.button, event.source, event.direction) == key_press && !state.released {
            return if self.key_bursting.get() {
                Verdict::Suppress
            } else {
                state.delivered = Delivered::Down;
                state.injected_down = false;
                Verdict::Pass
            };
        }
        let verdict = match (event.source, event.direction) {
            (Source::Physical, Direction::Down) => {
                state.released = false;
                state.delivered = Delivered::Down;
                state.injected_down = false;
                state.unsettled = false;
                Verdict::Pass
            }
            (Source::Physical, Direction::Up) => {
                state.released = true;
                state.unsettled = event.button == Button::Key && state.injected_down;
                state.injected_down = false;
                if state.delivered == Delivered::Up {
                    Verdict::Suppress
                } else {
                    state.delivered = Delivered::Up;
                    Verdict::Pass
                }
            }
            (Source::Tagged, _) => {
                if state.released {
                    if event.direction == Direction::Up && std::mem::take(&mut state.unsettled) {
                        Verdict::Pass
                    } else {
                        Verdict::Suppress
                    }
                } else {
                    state.injected_down = event.direction == Direction::Down;
                    state.delivered = match event.direction {
                        Direction::Down => Delivered::Down,
                        Direction::Up => Delivered::Up,
                    };
                    Verdict::Pass
                }
            }
        };
        self.inbox.send(Input::Observed(event));
        verdict
    }

    /// Ends `button`'s burst, or stops one starting, until its next physical
    /// press. The backend calls this when a modifier the chosen key needs is
    /// up while the key is down.
    pub fn interrupt(&mut self, button: Button) {
        self.inbox.send(Input::Interrupted(button));
    }

    /// Forgets what applications hold for every button, so the next physical
    /// up passes. The backend calls this on the observing thread during
    /// [`Observe::reinstall`](crate::Observe::reinstall), after removing the
    /// old observation and before installing the new one (D8).
    pub fn reset_delivered(&mut self) {
        for state in &mut self.buttons {
            state.delivered = Delivered::Unknown;
        }
    }

    /// Forgets the key's hold, because [`Button::Key`] is another key from now
    /// on.
    pub fn reset_key(&mut self) {
        self.buttons[Button::Key.index()] = RELEASED;
    }
}

/// The sending end of the scheduler thread's queue, shared by the gate and the
/// [`Controller`](crate::Controller).
#[derive(Clone)]
pub(crate) struct Inbox {
    tx: Sender<Input>,
    clock: Arc<dyn Clock>,
}

impl Inbox {
    pub(crate) fn new(tx: Sender<Input>, clock: Arc<dyn Clock>) -> Inbox {
        Inbox { tx, clock }
    }

    pub(crate) fn send(&self, input: Input) {
        // A send fails only once the scheduler thread has exited after
        // shutdown, when nothing is left to act on the input.
        if self.tx.send(input).is_ok() {
            self.clock.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use super::*;
    use crate::clock::StdClock;

    fn gate() -> (ButtonGate, Receiver<Input>) {
        let (gate, rx, _) = gate_and_bursting();
        (gate, rx)
    }

    fn gate_and_bursting() -> (ButtonGate, Receiver<Input>, KeyBursting) {
        let (tx, rx) = mpsc::channel();
        let bursting = KeyBursting::default();
        let inbox = Inbox::new(tx, Arc::new(StdClock::new()));
        (ButtonGate::new(inbox, bursting.clone()), rx, bursting)
    }

    fn event(direction: Direction, source: Source) -> ButtonEvent {
        ButtonEvent {
            button: Button::Left,
            direction,
            source,
        }
    }

    use Direction::{Down, Up};
    use Source::{Physical, Tagged};
    use Verdict::{Pass, Suppress};

    fn run(events: &[(Direction, Source)]) -> Vec<Verdict> {
        let (mut gate, _rx) = gate();
        events
            .iter()
            .map(|&(d, s)| gate.observe(event(d, s)))
            .collect()
    }

    #[test]
    fn plain_physical_click_passes() {
        assert_eq!(run(&[(Down, Physical), (Up, Physical)]), [Pass, Pass]);
    }

    #[test]
    fn tagged_events_pass_while_held() {
        assert_eq!(
            run(&[
                (Down, Physical),
                (Up, Tagged),
                (Down, Tagged),
                (Up, Physical)
            ]),
            [Pass, Pass, Pass, Pass]
        );
    }

    #[test]
    fn physical_up_after_delivered_up_is_suppressed_and_later_tags_too() {
        assert_eq!(
            run(&[
                (Down, Physical),
                (Up, Tagged),
                (Up, Physical),
                (Down, Tagged)
            ]),
            [Pass, Pass, Suppress, Suppress]
        );
    }

    #[test]
    fn tags_in_flight_after_physical_up_are_suppressed() {
        assert_eq!(
            run(&[
                (Down, Physical),
                (Up, Physical),
                (Up, Tagged),
                (Down, Tagged)
            ]),
            [Pass, Pass, Suppress, Suppress]
        );
    }

    #[test]
    fn tag_before_any_press_is_suppressed() {
        assert_eq!(run(&[(Up, Tagged)]), [Suppress]);
    }

    #[test]
    fn reset_lets_the_next_physical_up_pass() {
        let (mut gate, _rx) = gate();
        gate.observe(event(Down, Physical));
        gate.observe(event(Up, Tagged));
        gate.reset_delivered();
        assert_eq!(gate.observe(event(Up, Physical)), Pass);
    }

    #[test]
    fn buttons_are_independent() {
        let (mut gate, _rx) = gate();
        gate.observe(event(Down, Physical));
        let right_tag = ButtonEvent {
            button: Button::Right,
            direction: Up,
            source: Tagged,
        };
        assert_eq!(gate.observe(right_tag), Suppress);
    }

    fn key(direction: Direction, source: Source) -> ButtonEvent {
        ButtonEvent {
            button: Button::Key,
            direction,
            source,
        }
    }

    #[test]
    fn one_injected_up_of_a_key_passes_after_a_release_that_followed_an_injected_down() {
        let events = [
            (Down, Physical),
            (Up, Tagged),
            (Down, Tagged),
            (Up, Physical),
            (Down, Tagged),
            (Up, Tagged),
            (Up, Tagged),
        ];
        let (mut gate, _rx) = gate();
        assert_eq!(
            events.map(|(d, s)| gate.observe(key(d, s))),
            [Pass, Pass, Pass, Pass, Suppress, Pass, Suppress]
        );
        assert_eq!(
            run(&events),
            [Pass, Pass, Pass, Pass, Suppress, Suppress, Suppress]
        );
    }

    #[test]
    fn a_keys_repeats_pass_except_during_a_burst_and_are_never_queued() {
        let (mut gate, rx, bursting) = gate_and_bursting();
        let events = [
            (false, key(Down, Physical), Pass),
            (false, key(Down, Physical), Pass),
            (true, key(Up, Tagged), Pass),
            (true, key(Down, Physical), Suppress),
            // The burst ended on an up, so the repeat is what applications
            // hold, and the release must reach them.
            (false, key(Down, Physical), Pass),
            (false, key(Up, Physical), Pass),
            (false, key(Down, Physical), Pass),
        ];
        for (i, (in_burst, event, verdict)) in events.into_iter().enumerate() {
            bursting.set(in_burst);
            assert_eq!(gate.observe(event), verdict, "event {i}");
        }
        let physical_downs = rx
            .try_iter()
            .filter(|i| matches!(i, Input::Observed(e) if *e == key(Down, Physical)))
            .count();
        assert_eq!(physical_downs, 2);
    }

    #[test]
    fn a_held_keys_next_down_is_a_press_only_once_the_key_is_another() {
        let (mut gate, rx) = gate();
        gate.observe(key(Down, Physical));
        gate.reset_delivered();
        gate.observe(key(Down, Physical));
        assert_eq!(rx.try_iter().count(), 1);
        gate.reset_key();
        gate.observe(key(Down, Physical));
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn every_event_is_queued_for_the_scheduler() {
        let (mut gate, rx) = gate();
        gate.observe(event(Down, Physical));
        gate.observe(event(Up, Tagged));
        let queued: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            queued.as_slice(),
            [Input::Observed(a), Input::Observed(b)]
                if *a == event(Down, Physical) && *b == event(Up, Tagged)
        ));
    }
}
