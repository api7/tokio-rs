#![warn(rust_2018_idioms)]
#![cfg(all(feature = "full", tokio_unstable, target_os = "linux"))]

//! A host that adds `event_fd` to its own epoll set with `EPOLLET` misses
//! the I/O events that one driver turn leaves behind: more readiness than
//! `max_io_events_per_tick` raises one edge, and `next_sleep` reports `None`
//! once the woken tasks have run, so the host sleeps with events pending.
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
