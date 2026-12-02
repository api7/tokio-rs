#![warn(rust_2018_idioms)]
#![cfg(all(feature = "external-io-probe", target_os = "linux"))]

//! Tests for a `LocalRuntime` whose I/O and timers a host event loop drives
//! through `tokio::runtime::external_io`. The host here is a separate Mio
//! poll loop, like the event loop of a server that embeds Tokio.

use std::cell::Cell;
use std::collections::HashMap;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{
    SocketAddr, TcpListener as StdTcpListener, TcpStream as StdTcpStream, UdpSocket as StdUdpSocket,
};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mio::unix::SourceFd;
use mio::{Events, Poll, Registry, Token, Waker};
use tokio::io::{Interest, Ready};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::runtime::external_io::{ExternalIo, ExternalReadiness, ExternalRegistration};
use tokio::runtime::{Builder, LocalRuntime};
use tokio::task::JoinHandle;

/// The token of the `Waker` that `ExternalIo::wake` uses.
const WAKE_TOKEN: Token = Token(usize::MAX);

/// A Mio poll loop that drives a runtime, as a host server would.
#[derive(Clone)]
struct Host(Arc<HostState>);

struct HostState {
    poll: Mutex<Poll>,
    registry: Registry,
    waker: Waker,
    next_token: AtomicUsize,
    sinks: Mutex<HashMap<Token, ExternalReadiness>>,
    last_sink: Mutex<Option<ExternalReadiness>>,
    fail_register: AtomicBool,
    fail_detach: AtomicBool,
    counts: Counts,
}

#[derive(Default)]
struct Counts {
    registered: AtomicUsize,
    detached: AtomicUsize,
    retired: AtomicUsize,
    wakes: AtomicUsize,
}

impl Host {
    fn new() -> Host {
        let poll = Poll::new().unwrap();
        let registry = poll.registry().try_clone().unwrap();
        let waker = Waker::new(&registry, WAKE_TOKEN).unwrap();
        Host(Arc::new(HostState {
            poll: Mutex::new(poll),
            registry,
            waker,
            next_token: AtomicUsize::new(0),
            sinks: Mutex::default(),
            last_sink: Mutex::default(),
            fail_register: AtomicBool::new(false),
            fail_detach: AtomicBool::new(false),
            counts: Counts::default(),
        }))
    }

    fn runtime(&self) -> LocalRuntime {
        Builder::new_current_thread()
            .build_local_with_external_io(Arc::new(self.clone()))
            .unwrap()
    }

    /// Runs `future` as a local task until it completes, and returns its
    /// output.
    fn run<F>(&self, rt: &mut LocalRuntime, future: F) -> F::Output
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        let task = rt.spawn_local(future);
        self.run_until(rt, || task.is_finished());
        join(task)
    }

    /// Ticks `rt` and dispatches socket readiness until `done` returns `true`.
    fn run_until(&self, rt: &mut LocalRuntime, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let next = rt.external_io_tick(64);
            if done() {
                return;
            }
            assert!(Instant::now() < deadline, "the runtime made no progress");
            let limit = Duration::from_millis(100);
            self.dispatch(next.unwrap_or(limit).min(limit));
        }
    }

    /// Waits up to `timeout` for events, and delivers socket readiness to
    /// Tokio.
    fn dispatch(&self, timeout: Duration) {
        let mut events = Events::with_capacity(16);
        if let Err(error) = self.0.poll.lock().unwrap().poll(&mut events, Some(timeout)) {
            assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
            return;
        }
        for event in &events {
            // Deliver outside the lock, as waking a task can call `wake`. The
            // waker's own events have no sink.
            let sink = self.0.sinks.lock().unwrap().get(&event.token()).cloned();
            if let Some(sink) = sink {
                sink.deliver(ready_of(event));
            }
        }
    }

    fn last_sink(&self) -> ExternalReadiness {
        self.0.last_sink.lock().unwrap().clone().unwrap()
    }

    /// Returns how many sockets were registered, detached and retired.
    fn counts(&self) -> (usize, usize, usize) {
        let counts = &self.0.counts;
        (
            counts.registered.load(SeqCst),
            counts.detached.load(SeqCst),
            counts.retired.load(SeqCst),
        )
    }

    fn wakes(&self) -> usize {
        self.0.counts.wakes.load(SeqCst)
    }
}

impl ExternalIo for Host {
    fn register(
        &self,
        fd: BorrowedFd<'_>,
        interest: Interest,
        sink: ExternalReadiness,
    ) -> io::Result<Box<dyn ExternalRegistration>> {
        assert!(interest.is_readable() && interest.is_writable());
        if self.0.fail_register.load(SeqCst) {
            return Err(io::Error::other("the host refused the socket"));
        }

        let token = Token(self.0.next_token.fetch_add(1, SeqCst));
        // Store the sink first, so that the first event finds it.
        self.0.sinks.lock().unwrap().insert(token, sink.clone());
        let interests = mio::Interest::READABLE | mio::Interest::WRITABLE;
        let raw_fd = fd.as_raw_fd();
        if let Err(error) = self
            .0
            .registry
            .register(&mut SourceFd(&raw_fd), token, interests)
        {
            self.0.sinks.lock().unwrap().remove(&token);
            return Err(error);
        }
        *self.0.last_sink.lock().unwrap() = Some(sink);
        self.0.counts.registered.fetch_add(1, SeqCst);

        Ok(Box::new(Registration {
            host: self.clone(),
            fd: fd.as_raw_fd(),
            token,
        }))
    }

    fn wake(&self) {
        self.0.counts.wakes.fetch_add(1, SeqCst);
        self.0.waker.wake().unwrap();
    }
}

struct Registration {
    host: Host,
    fd: RawFd,
    token: Token,
}

impl Registration {
    fn remove(&self, fd: RawFd) -> io::Result<()> {
        self.host.0.registry.deregister(&mut SourceFd(&fd))?;
        self.host.0.sinks.lock().unwrap().remove(&self.token);
        Ok(())
    }
}

impl ExternalRegistration for Registration {
    fn detach(&self) -> io::Result<()> {
        if self.host.0.fail_detach.load(SeqCst) {
            return Err(io::Error::other("the host cannot detach the socket"));
        }
        self.remove(self.fd)?;
        self.host.0.counts.detached.fetch_add(1, SeqCst);
        Ok(())
    }

    fn retire(self: Box<Self>, fd: OwnedFd) {
        assert_eq!(fd.as_raw_fd(), self.fd);
        self.remove(fd.as_raw_fd()).unwrap();
        self.host.0.counts.retired.fetch_add(1, SeqCst);
        // Dropping `fd` closes the socket.
    }
}

fn ready_of(event: &mio::event::Event) -> Ready {
    let mut ready = Ready::EMPTY;
    for (is_set, flag) in [
        (event.is_readable(), Ready::READABLE),
        (event.is_writable(), Ready::WRITABLE),
        (event.is_read_closed(), Ready::READ_CLOSED),
        (event.is_write_closed(), Ready::WRITE_CLOSED),
        (event.is_error(), Ready::ERROR),
    ] {
        if is_set {
            ready |= flag;
        }
    }
    ready
}

/// Returns the output of a finished task, or resumes its panic.
fn join<T>(task: JoinHandle<T>) -> T {
    match futures::executor::block_on(task) {
        Ok(output) => output,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// Accepts one connection and echoes `len` bytes back.
fn echo_peer(len: usize) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut data = vec![0; len];
        stream.read_exact(&mut data).unwrap();
        stream.write_all(&data).unwrap();
    });
    (addr, peer)
}

async fn write_all(stream: &TcpStream, data: &[u8]) {
    let mut written = 0;
    while written < data.len() {
        stream.writable().await.unwrap();
        match stream.try_write(&data[written..]) {
            Ok(n) => written += n,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("write failed: {error}"),
        }
    }
}

async fn read_exact(stream: &TcpStream, buf: &mut [u8]) {
    let mut read = 0;
    while read < buf.len() {
        stream.readable().await.unwrap();
        match stream.try_read(&mut buf[read..]) {
            Ok(0) => panic!("the peer closed the connection"),
            Ok(n) => read += n,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("read failed: {error}"),
        }
    }
}

#[test]
fn tcp_stream_round_trip() {
    let host = Host::new();
    let mut rt = host.runtime();
    let (addr, peer) = echo_peer(5);

    let reply = host.run(&mut rt, async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        write_all(&stream, b"hello").await;
        let mut reply = [0; 5];
        read_exact(&stream, &mut reply).await;
        reply
    });
    peer.join().unwrap();

    assert_eq!(&reply, b"hello");
    // The task dropped the stream, which retired it.
    assert_eq!(host.counts(), (1, 0, 1));
    assert!(!host.last_sink().deliver(Ready::READABLE));
}

#[test]
fn udp_socket_round_trip() {
    let host = Host::new();
    let mut rt = host.runtime();
    let peer = StdUdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let peer_addr = peer.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let mut buf = [0; 16];
        let (n, from) = peer.recv_from(&mut buf).unwrap();
        peer.send_to(&buf[..n], from).unwrap();
    });

    let reply = host.run(&mut rt, async move {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.send_to(b"ping", peer_addr).await.unwrap();
        let mut buf = [0; 16];
        let (n, from) = socket.recv_from(&mut buf).await.unwrap();
        assert_eq!(from, peer_addr);
        buf[..n].to_vec()
    });
    peer.join().unwrap();

    assert_eq!(reply, b"ping");
    assert_eq!(host.counts(), (1, 0, 1));
}

#[test]
fn many_sockets_share_the_host() {
    const SOCKETS: usize = 32;
    let host = Host::new();
    let mut rt = host.runtime();
    let mut peers = Vec::new();
    let mut tasks = Vec::new();
    for i in 0..SOCKETS {
        let (addr, peer) = echo_peer(64);
        peers.push(peer);
        tasks.push(rt.spawn_local(async move {
            let stream = TcpStream::connect(addr).await.unwrap();
            let data = [i as u8; 64];
            write_all(&stream, &data).await;
            let mut reply = [0; 64];
            read_exact(&stream, &mut reply).await;
            reply == data
        }));
    }

    host.run_until(&mut rt, || tasks.iter().all(|task| task.is_finished()));
    for (task, peer) in tasks.into_iter().zip(peers) {
        // Each socket got its own reply.
        assert!(join(task));
        peer.join().unwrap();
    }
    assert_eq!(host.counts(), (SOCKETS, 0, SOCKETS));
}

#[test]
fn into_std_detaches_the_socket() {
    let host = Host::new();
    let mut rt = host.runtime();
    let (addr, peer) = echo_peer(2);
    let stream = StdTcpStream::connect(addr).unwrap();
    stream.set_nonblocking(true).unwrap();

    let mut stream = host.run(&mut rt, async move {
        let stream = TcpStream::from_std(stream).unwrap();
        write_all(&stream, b"a").await;
        stream.into_std().unwrap()
    });
    assert_eq!(host.counts(), (1, 1, 0));
    assert!(!host.last_sink().deliver(Ready::READABLE));

    // The socket left Tokio, and it is still open.
    stream.set_nonblocking(false).unwrap();
    stream.write_all(b"b").unwrap();
    let mut reply = [0; 2];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"ab");
    peer.join().unwrap();
}

#[test]
fn a_failed_detach_retires_the_socket_on_drop() {
    let host = Host::new();
    let mut rt = host.runtime();
    // The connection waits in the backlog; nothing needs to accept it.
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    host.0.fail_detach.store(true, SeqCst);

    let error = host.run(&mut rt, async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        stream.into_std().unwrap_err()
    });

    assert_eq!(error.to_string(), "the host cannot detach the socket");
    assert_eq!(host.counts(), (1, 0, 1));
}

#[test]
fn a_failed_registration_is_returned() {
    let host = Host::new();
    let mut rt = host.runtime();
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    host.0.fail_register.store(true, SeqCst);

    let error = host.run(&mut rt, async move {
        TcpStream::connect(addr).await.unwrap_err()
    });

    assert_eq!(error.to_string(), "the host refused the socket");
    assert_eq!(host.counts(), (0, 0, 0));
}

#[test]
fn listeners_are_not_supported() {
    let host = Host::new();
    let mut rt = host.runtime();

    let error = host.run(&mut rt, async {
        TcpListener::bind("127.0.0.1:0").await.unwrap_err()
    });

    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert_eq!(host.counts(), (0, 0, 0));
}

#[cfg(feature = "signal")]
#[test]
fn signals_are_not_supported() {
    use tokio::signal::unix::{signal, SignalKind};

    let rt = Host::new().runtime();
    let _guard = rt.enter();
    let error = signal(SignalKind::hangup()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}

#[cfg(feature = "process")]
#[test]
fn processes_are_not_started() {
    let rt = Host::new().runtime();
    let _guard = rt.enter();
    let dir = tempfile::tempdir().unwrap();
    let started = dir.path().join("started");

    let error = tokio::process::Command::new("touch")
        .arg(&started)
        .spawn()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    #[cfg(tokio_unstable)]
    {
        let error = tokio::process::Command::new("touch")
            .arg(&started)
            .spawn_with(std::process::Command::spawn)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
    // A started process would have created the file by now, and nothing
    // would reap it.
    thread::sleep(Duration::from_millis(200));
    assert!(!started.exists());
}

#[cfg(all(tokio_unstable, feature = "io-uring", feature = "fs"))]
#[test]
fn file_operations_use_the_blocking_pool() {
    let host = Host::new();
    let mut rt = host.runtime();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"data").unwrap();
    let path = file.path().to_owned();

    // io_uring cannot run here, as Tokio has no Mio registry to watch its
    // completions with.
    let data = host.run(&mut rt, async move { tokio::fs::read(path).await.unwrap() });
    assert_eq!(data, b"data");
}

#[test]
fn ticks_report_the_next_timer() {
    let host = Host::new();
    let mut rt = host.runtime();
    let start = Instant::now();
    let task = rt.spawn_local(async { tokio::time::sleep(Duration::from_millis(50)).await });

    let delay = rt.external_io_tick(64).expect("the task set a timer");
    // Timers round their deadline up to the next millisecond.
    assert!(
        delay > Duration::ZERO && delay <= Duration::from_millis(51),
        "{delay:?}"
    );

    host.run_until(&mut rt, || task.is_finished());
    assert!(start.elapsed() >= Duration::from_millis(50));
    // No timer and no task is left.
    assert_eq!(rt.external_io_tick(64), None);
}

#[test]
fn ticks_run_at_most_max_tasks() {
    let host = Host::new();
    let mut rt = host.runtime();
    let runs = Rc::new(Cell::new(0));
    for _ in 0..3 {
        let runs = runs.clone();
        rt.spawn_local(async move { runs.set(runs.get() + 1) });
    }

    assert_eq!(rt.external_io_tick(1), Some(Duration::ZERO));
    assert_eq!(runs.get(), 1);
    assert_eq!(rt.external_io_tick(1), Some(Duration::ZERO));
    assert_eq!(runs.get(), 2);
    assert_eq!(rt.external_io_tick(1), None);
    assert_eq!(runs.get(), 3);
}

#[test]
fn ticks_without_a_task_budget_only_run_timers() {
    let host = Host::new();
    let mut rt = host.runtime();
    let runs = Rc::new(Cell::new(0));
    let task = rt.spawn_local({
        let runs = runs.clone();
        async move {
            runs.set(runs.get() + 1);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // The task is ready, but the tick does not run it.
    assert_eq!(rt.external_io_tick(0), Some(Duration::ZERO));
    assert_eq!(runs.get(), 0);
    // The task runs and sets its timer.
    assert!(rt.external_io_tick(1).is_some());
    assert_eq!(runs.get(), 1);

    // Once the timer is due, a tick runs it, and the task is ready again.
    let deadline = Instant::now() + Duration::from_secs(10);
    while rt.external_io_tick(0) != Some(Duration::ZERO) {
        assert!(Instant::now() < deadline, "the timer did not fire");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!task.is_finished());
    assert_eq!(rt.external_io_tick(1), None);
    assert!(task.is_finished());
}

#[test]
fn spawning_from_another_thread_wakes_the_host() {
    let host = Host::new();
    let mut rt = host.runtime();
    assert_eq!(rt.external_io_tick(64), None);
    let wakes = host.wakes();

    let done = Arc::new(AtomicBool::new(false));
    let handle = rt.handle().clone();
    let flag = done.clone();
    thread::spawn(move || {
        handle.spawn(async move { flag.store(true, SeqCst) });
    })
    .join()
    .unwrap();

    assert!(host.wakes() > wakes);
    host.run_until(&mut rt, || done.load(SeqCst));
}

#[test]
fn spawning_before_the_first_tick_wakes_the_host() {
    let host = Host::new();
    let mut rt = host.runtime();
    let wakes = host.wakes();

    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    rt.handle().spawn(async move { flag.store(true, SeqCst) });

    assert!(host.wakes() > wakes);
    host.run_until(&mut rt, || done.load(SeqCst));
}

#[test]
fn dropping_the_runtime_retires_its_sockets() {
    let host = Host::new();
    let mut rt = host.runtime();
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let connected = Rc::new(Cell::new(false));
    let flag = connected.clone();
    rt.spawn_local(async move {
        let _stream = TcpStream::connect(addr).await.unwrap();
        flag.set(true);
        std::future::pending::<()>().await;
    });

    host.run_until(&mut rt, || connected.get());
    assert_eq!(host.counts(), (1, 0, 0));
    drop(rt);
    assert_eq!(host.counts(), (1, 0, 1));
}

#[test]
fn readiness_is_delivered_again_after_would_block() {
    // Enough data to fill the socket buffers, so that both directions hit
    // `WouldBlock` and wait for the host to report the next edge.
    const LEN: usize = 16 << 20;
    let host = Host::new();
    let mut rt = host.runtime();
    let (addr, peer) = echo_peer(LEN);
    let data: Vec<u8> = (0..LEN).map(|i| i as u8).collect();
    let sent = data.clone();

    let reply = host.run(&mut rt, async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        write_all(&stream, &sent).await;
        let mut reply = vec![0; LEN];
        read_exact(&stream, &mut reply).await;
        reply
    });
    peer.join().unwrap();

    assert!(reply == data);
}

#[test]
fn the_peer_closing_the_connection_is_reported() {
    let host = Host::new();
    let mut rt = host.runtime();
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = thread::spawn(move || drop(listener.accept().unwrap()));

    let (read_closed, read) = host.run(&mut rt, async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        loop {
            let ready = stream.ready(Interest::READABLE).await.unwrap();
            match stream.try_read(&mut [0; 16]) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => break (ready.is_read_closed(), result.unwrap()),
            }
        }
    });
    peer.join().unwrap();

    // The host reported the end of the stream, and the read returned it.
    assert_eq!((read_closed, read), (true, 0));
}

#[test]
fn a_reset_connection_reports_the_error() {
    let host = Host::new();
    let mut rt = host.runtime();
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let peer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        // Reset the connection only once it is connected, so that `connect`
        // succeeds.
        rx.recv().unwrap();
        // Closing with a zero linger time resets the connection.
        socket2::SockRef::from(&stream)
            .set_linger(Some(Duration::ZERO))
            .unwrap();
    });

    let error = host.run(&mut rt, async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        tx.send(()).unwrap();
        loop {
            stream.readable().await.unwrap();
            match stream.try_read(&mut [0; 16]) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => break result.unwrap_err(),
            }
        }
    });
    peer.join().unwrap();

    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn error_readiness_only_wakes_tasks_that_wait_for_errors() {
    let host = Host::new();
    let mut rt = host.runtime();
    // The connection waits in the backlog; nothing needs to accept it.
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stream = host.run(
        &mut rt,
        async move { TcpStream::connect(addr).await.unwrap() },
    );
    let stream = Rc::new(stream);
    let sink = host.last_sink();
    let wait = |interest| {
        let stream = stream.clone();
        async move { stream.ready(interest).await.unwrap() }
    };
    let reader = rt.spawn_local(wait(Interest::READABLE));
    let error_waiter = rt.spawn_local(wait(Interest::ERROR));
    rt.external_io_tick(64);

    assert!(sink.deliver(Ready::ERROR));
    rt.external_io_tick(64);
    assert!(error_waiter.is_finished());
    assert!(!reader.is_finished());

    // As with Mio, a closed direction wakes its tasks.
    assert!(sink.deliver(Ready::READ_CLOSED));
    rt.external_io_tick(64);
    assert!(join(error_waiter).is_error());
    assert!(join(reader).is_read_closed());
}

#[test]
fn sockets_that_outlive_the_runtime_ignore_readiness() {
    let host = Host::new();
    let mut rt = host.runtime();
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stream = host.run(
        &mut rt,
        async move { TcpStream::connect(addr).await.unwrap() },
    );

    drop(rt);
    assert!(!host.last_sink().deliver(Ready::READABLE));
    assert_eq!(host.counts(), (1, 0, 0));
    drop(stream);
    assert_eq!(host.counts(), (1, 0, 1));
}

#[test]
#[should_panic(expected = "cannot wait by itself")]
fn block_on_panics_instead_of_waiting() {
    let host = Host::new();
    let rt = host.runtime();
    rt.block_on(async { tokio::time::sleep(Duration::from_millis(10)).await });
}

#[test]
#[should_panic(expected = "requires a runtime built with")]
fn ticking_a_native_runtime_panics() {
    let mut rt = Builder::new_current_thread()
        .build_local(Default::default())
        .unwrap();
    let _ = rt.external_io_tick(1);
}

#[test]
fn unsupported_builders_are_rejected() {
    #[cfg(feature = "rt-multi-thread")]
    {
        let error = Builder::new_multi_thread()
            .build_local_with_external_io(Arc::new(Host::new()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    #[cfg(feature = "test-util")]
    {
        let error = Builder::new_current_thread()
            .start_paused(true)
            .build_local_with_external_io(Arc::new(Host::new()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    #[cfg(tokio_unstable)]
    {
        let error = Builder::new_current_thread()
            .unhandled_panic(tokio::runtime::UnhandledPanic::ShutdownRuntime)
            .build_local_with_external_io(Arc::new(Host::new()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(feature = "test-util")]
#[test]
#[should_panic(expected = "without external I/O")]
fn the_clock_cannot_be_paused() {
    let rt = Host::new().runtime();
    let _guard = rt.enter();
    tokio::time::pause();
}
