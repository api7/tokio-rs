#![warn(rust_2018_idioms)]
#![cfg(all(feature = "full", tokio_unstable, target_os = "linux"))]

//! A host that adds `event_fd` to its own epoll set with `EPOLLET` can
//! sleep while readiness is pending in the reactor, in two ways:
//!
//! - One driver turn takes at most `max_io_events_per_tick` events. More
//!   readiness than that raises one edge, and `next_sleep` reports `None`
//!   once the woken tasks have run, with the rest still queued.
//! - While tasks are ready, a tick skips the driver turn until
//!   `event_interval` tasks have run since the last one. An edge that the
//!   host consumes between two such ticks is followed by no turn at all.
//!
//! Level-triggered, the same host is woken again and finishes.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tokio::runtime::Builder;

const SOCKETS: usize = 16;
const EVENTS_PER_TICK: usize = 4;

/// Returns how many of `SOCKETS` readable tasks completed before the host's
/// wait timed out.
fn run(edge_triggered: bool) -> usize {
    let mut el = Builder::new_current_thread()
        .enable_all()
        .max_io_events_per_tick(EVENTS_PER_TICK)
        .build_event_loop()
        .unwrap();

    let mut peers = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..SOCKETS {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_nonblocking(true).unwrap();
        let _guard = el.enter();
        let a = tokio::net::UnixStream::from_std(a).unwrap();
        tasks.push(
            el.handle()
                .spawn(async move { a.readable().await.unwrap() }),
        );
        peers.push(b);
    }

    // The host's own epoll set, holding only the runtime's descriptor.
    let ep = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    assert!(ep >= 0);
    let fd = el.event_fd().unwrap().as_raw_fd();
    let flags = if edge_triggered { libc::EPOLLET } else { 0 };
    let mut ev = libc::epoll_event {
        events: libc::EPOLLIN as u32 | flags as u32,
        u64: 0,
    };
    assert_eq!(
        unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut ev) },
        0
    );

    let drain = |el: &mut tokio::runtime::EventLoop| loop {
        el.tick(64);
        if el.next_sleep() != Some(Duration::ZERO) {
            break;
        }
    };

    // Run the tasks to their first `readable().await`, then make every
    // socket readable at once.
    drain(&mut el);
    assert_eq!(el.next_sleep(), None);
    for b in &peers {
        use std::io::Write;
        (&*b).write_all(b"x").unwrap();
    }

    while !tasks.iter().all(|t| t.is_finished()) {
        let mut out = libc::epoll_event { events: 0, u64: 0 };
        // Nothing else can wake the host; one second stands for "forever".
        if unsafe { libc::epoll_wait(ep, &mut out, 1, 1000) } == 0 {
            break;
        }
        drain(&mut el);
    }

    // Stalled with readiness pending in the reactor, the runtime still
    // tells the host that it has nothing to do.
    if !tasks.iter().all(|t| t.is_finished()) {
        assert_eq!(el.next_sleep(), None);
    }
    unsafe { libc::close(ep) };
    tasks.iter().filter(|t| t.is_finished()).count()
}

#[test]
fn level_triggered_host_sees_every_event() {
    assert_eq!(run(false), SOCKETS);
}

#[test]
fn edge_triggered_host_misses_events_left_after_a_turn() {
    let done = run(true);
    println!("edge-triggered host: {done} of {SOCKETS} tasks woke");
    // Documents the current behavior: an edge-triggered host stalls.
    assert!(done < SOCKETS, "every task woke ({done})");
}

/// Returns whether a task waiting for one socket woke, when the socket
/// became readable between two ticks while another task kept yielding. The
/// host handles its own events between ticks: with work ready it waits with
/// a zero timeout and ticks again, otherwise it sleeps on the descriptor.
fn run_skipped_turn(edge_triggered: bool) -> bool {
    use std::io::Write;

    let mut el = Builder::new_current_thread()
        .enable_all()
        .build_event_loop()
        .unwrap();

    let (a, b) = UnixStream::pair().unwrap();
    a.set_nonblocking(true).unwrap();
    let reader = {
        let _guard = el.enter();
        let a = tokio::net::UnixStream::from_std(a).unwrap();
        el.handle()
            .spawn(async move { a.readable().await.unwrap() })
    };

    let ep = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    assert!(ep >= 0);
    let fd = el.event_fd().unwrap().as_raw_fd();
    let flags = if edge_triggered { libc::EPOLLET } else { 0 };
    let mut ev = libc::epoll_event {
        events: libc::EPOLLIN as u32 | flags as u32,
        u64: 0,
    };
    assert_eq!(
        unsafe { libc::epoll_ctl(ep, libc::EPOLL_CTL_ADD, fd, &mut ev) },
        0
    );
    let wait = |timeout_ms| {
        let mut out = libc::epoll_event { events: 0, u64: 0 };
        let n = unsafe { libc::epoll_wait(ep, &mut out, 1, timeout_ms) };
        n > 0
    };
    let drain = |el: &mut tokio::runtime::EventLoop| loop {
        el.tick(64);
        if el.next_sleep() != Some(Duration::ZERO) {
            break;
        }
    };

    // Run the reader to its `readable().await`, until the host is idle.
    drain(&mut el);
    while wait(0) {
        drain(&mut el);
    }
    assert_eq!(el.next_sleep(), None);

    // A task that yields keeps work ready across ticks.
    el.handle().spawn(async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    });

    let mut ready = false;
    let mut written = false;
    while !reader.is_finished() {
        // One second stands for "forever".
        if !wait(if ready { 0 } else { 1000 }) && !ready {
            break;
        }
        el.tick(64);
        ready = el.next_sleep() == Some(Duration::ZERO);
        if ready && !written {
            // Readiness arrives between two ticks.
            (&b).write_all(b"x").unwrap();
            written = true;
        }
    }
    assert!(written);

    // Stalled with readiness pending in the reactor, the runtime still
    // tells the host that it has nothing to do.
    if !reader.is_finished() {
        assert_eq!(el.next_sleep(), None);
    }
    unsafe { libc::close(ep) };
    reader.is_finished()
}

#[test]
fn level_triggered_host_sees_readiness_across_a_skipped_turn() {
    assert!(run_skipped_turn(false));
}

#[test]
fn edge_triggered_host_misses_readiness_across_a_skipped_turn() {
    let woke = run_skipped_turn(true);
    println!("edge-triggered host, skipped turn: reader woke = {woke}");
    // Documents the current behavior: an edge-triggered host stalls.
    assert!(!woke, "the reader woke");
}
