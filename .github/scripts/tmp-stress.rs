
#[test]
fn tmp_stress_release_at_an_injected_down() {
    let _desktop = desktop();
    let target = KeyTarget::focused();
    let clicker = holding_e(Modifiers::default());
    target.take_e();
    let mut stuck = [0; 2];
    let mut doubled = 0;
    for i in 0..200u64 {
        let start = std::time::Instant::now();
        e(Direction::Down);
        // The burst starts 100 ms in and a down is due every 10 ms.
        let hold = Duration::from_micros(150_000 + (i % 40) * 50);
        while start.elapsed() < hold {
            std::hint::spin_loop();
        }
        e(Direction::Up);
        thread::sleep(Duration::from_millis(60));
        let received = target.take_e();
        for (n, r) in received.iter().enumerate() {
            if r.last() != Some(&Direction::Up) {
                stuck[n] += 1;
                println!("STRESS hold {hold:?} tail {:?}", &r[r.len().saturating_sub(4)..]);
            }
        }
        if received[0].windows(2).any(|w| w == [Direction::Up, Direction::Up]) {
            doubled += 1;
        }
    }
    clicker.shutdown().unwrap();
    println!("STRESS total: stuck by messages {}, by raw input {}, doubled ups {doubled}, of 200", stuck[0], stuck[1]);
}
