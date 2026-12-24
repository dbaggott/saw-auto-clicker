//! A key in place of the mouse: it bursts as a button does, through the
//! repeats a held key sends, and stops when a modifier or the choice changes.

use super::sim::*;
use crate::clock::Time;
use crate::gate::{Button, Direction, Source};
use crate::scheduler::Input;
use crate::settings::{ClickButtons, Hotkey, Key, Modifiers, Settings};

const KEY: Button = Button::Key;

fn hotkey(key: Key) -> Hotkey {
    Hotkey {
        modifiers: Modifiers::default(),
        key,
    }
}

fn holding(key: Key) -> Settings {
    Settings::new(10, ms(250), false, ClickButtons::Key(hotkey(key)), None)
        .unwrap()
        .with_apps(target_app_listed())
}

/// Holds the key from 0 to 1000 ms, repeating every 30 ms from 500 ms as
/// Windows does.
fn hold_with_repeats(sim: &mut Sim) {
    sim.press(KEY, at_ms(0));
    for at in (500..1_000).step_by(30) {
        sim.press(KEY, at_ms(at));
    }
    sim.release(KEY, at_ms(1_000));
}

#[test]
fn a_held_key_bursts_on_the_same_timing_as_a_button_despite_its_repeats() {
    let mut sim = Sim::enabled(holding(Key::E));
    hold_with_repeats(&mut sim);
    sim.run_until(at_ms(2_000));
    let mut button = Sim::enabled(settings(10, 250, false));
    button.press(Button::Left, at_ms(0));
    button.release(Button::Left, at_ms(1_000));
    button.run_until(at_ms(2_000));
    assert_eq!(sim.injections(KEY), button.injections(Button::Left));
    sim.assert_ends_cleanly(KEY, at_ms(1_000));
}

#[test]
fn repeats_before_the_burst_reach_applications_and_do_not_restart_the_delay() {
    let mut sim = Sim::enabled(holding(Key::E));
    for at in [0, 100, 200] {
        sim.press(KEY, at_ms(at));
    }
    sim.release(KEY, at_ms(1_000));
    sim.run_until(at_ms(2_000));
    let first_up = sim.injections(KEY)[0];
    assert_eq!(first_up.direction, Direction::Up);
    assert!(first_up.at < at_ms(350), "{first_up:?}");
    let physical = sim
        .delivered(KEY)
        .iter()
        .filter(|d| (d.source, d.direction) == (Source::Physical, Direction::Down))
        .count();
    assert_eq!(physical, 3);
}

#[test]
fn choosing_a_key_leaves_the_mouse_alone() {
    let mut sim = Sim::enabled(holding(Key::E));
    sim.press(Button::Left, at_ms(0));
    sim.release(Button::Left, at_ms(1_000));
    sim.run_until(at_ms(2_000));
    assert!(sim.injections(Button::Left).is_empty());
}

#[test]
fn an_interrupted_key_stops_until_its_next_press() {
    for interrupted in [100, 600] {
        let mut sim = Sim::enabled(holding(Key::E));
        hold_with_repeats(&mut sim);
        sim.control_at(at_ms(interrupted), Input::Interrupted(KEY));
        sim.press(KEY, at_ms(1_100));
        sim.release(KEY, at_ms(1_600));
        sim.run_until(at_ms(2_000));
        let injections = sim.injections(KEY);
        assert!(
            !injections
                .iter()
                .any(|i| i.at > at_ms(interrupted) && i.at < at_ms(1_100)),
            "{injections:?}"
        );
        assert!(injections.iter().any(|i| i.at > at_ms(1_100)));
        assert_eq!(sim.delivered(KEY).last().unwrap().direction, Direction::Up);
    }
}

/// What applications get last when the down injected at 750 ms, seen at 751 ms,
/// is followed by a release at `release`.
fn end_of_a_release_at(release: Time, interrupted: Option<Time>) -> Vec<(Direction, Source)> {
    let mut sim = Sim::enabled(holding(Key::E));
    sim.press(KEY, at_ms(0));
    if let Some(at) = interrupted {
        sim.control_at(at, Input::Interrupted(KEY));
    }
    sim.release(KEY, release);
    sim.run_until(at_ms(2_000));
    let delivered = sim.delivered(KEY);
    delivered[delivered.len() - 3..]
        .iter()
        .map(|d| (d.direction, d.source))
        .collect()
}

#[test]
fn a_release_that_an_injected_down_may_overtake_is_followed_by_an_injected_up() {
    use Direction::{Down, Up};
    use Source::{Physical, Tagged};
    let settled = [(Down, Tagged), (Up, Physical), (Up, Tagged)];
    assert_eq!(end_of_a_release_at(at_ms(752), None), settled);
    // Letting go of a modifier first has already ended the burst.
    assert_eq!(end_of_a_release_at(at_ms(755), Some(at_ms(752))), settled);
    let alone = [(Up, Tagged), (Down, Tagged), (Up, Physical)];
    assert_eq!(end_of_a_release_at(at_ms(780), None), alone);
}

#[test]
fn the_chosen_key_is_watched_and_changing_it_releases_a_running_burst() {
    let mut sim = Sim::enabled(holding(Key::E));
    sim.press(KEY, at_ms(0));
    sim.control_at(at_ms(600), Input::SetSettings(holding(Key::E)));
    // Just after the down due at 750 ms, before its echo.
    sim.control_at(at_us(750_500), Input::SetSettings(settings(10, 250, false)));
    sim.run_until(at_ms(2_000));
    assert_eq!(sim.watched_keys(), [Some(hotkey(Key::E)), None]);
    let injections = sim.injections(KEY);
    let last = injections.last().unwrap();
    assert_eq!((last.at, last.direction), (at_us(750_500), Direction::Up));
    assert_eq!(sim.delivered(KEY).last().unwrap().direction, Direction::Up);
}

#[test]
fn once_a_burst_is_cut_short_the_keys_own_repeats_reach_applications_again() {
    let mut sim = Sim::enabled(holding(Key::E));
    hold_with_repeats(&mut sim);
    sim.control_at(at_ms(700), Input::SetEnabled(false));
    sim.run_until(at_ms(2_000));
    let repeats: Vec<_> = sim
        .delivered(KEY)
        .into_iter()
        .filter(|d| d.source == Source::Physical && d.at > at_ms(300))
        .collect();
    assert!(repeats.iter().all(|d| d.at >= at_ms(700)), "{repeats:?}");
    assert!(repeats.len() > 5, "{repeats:?}");
    assert_eq!(sim.delivered(KEY).last().unwrap().direction, Direction::Up);
}

#[test]
fn a_key_already_held_when_enabling_starts_no_burst() {
    let mut sim = Sim::new(holding(Key::E));
    hold_with_repeats(&mut sim);
    sim.control_at(at_ms(600), Input::SetEnabled(true));
    sim.run_until(at_ms(2_000));
    assert!(sim.injections(KEY).is_empty());
}
