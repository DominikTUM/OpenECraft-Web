use super::*;

#[test]
fn waiting_and_holding_are_counted_per_place() {
    let mutex = Mutex::new(1);
    let place = |times: &[(String, Times)], line: u32| times.iter().find(|(p, _)| *p == format!("tests.rs:{line}")).map(|(_, t)| *t);
    let line = line!() + 2;
    for _ in 0..2 {
        let mut guard = lock(&mutex);
        *guard += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*lock(&mutex), 3);
    let t = place(&times(), line).expect("the place of the lock");
    assert_eq!(t.count, 2);
    assert!(t.held >= Duration::from_millis(10) && t.held_max >= Duration::from_millis(5), "{t:?}");
}

#[test]
fn a_waiting_request_is_counted_as_waiting() {
    let mutex = std::sync::Arc::new(Mutex::new(()));
    let held = lock(&mutex);
    let other = mutex.clone();
    let line = line!() + 1;
    let waiter = std::thread::spawn(move || drop(lock(&other)));
    std::thread::sleep(Duration::from_millis(20));
    drop(held);
    waiter.join().unwrap();
    let t = times().into_iter().find(|(p, _)| *p == format!("tests.rs:{line}")).unwrap().1;
    assert!(t.waited_max >= Duration::from_millis(15), "{t:?}");
}
