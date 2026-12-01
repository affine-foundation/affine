use anyhow::Result;
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub(super) struct Relay {
    address: SocketAddr,
    arm: Arc<AtomicBool>,
    delayed: Arc<AtomicBool>,
}

impl Relay {
    pub(super) fn start(destination: SocketAddrV4) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let arm = Arc::new(AtomicBool::new(false));
        let delayed = Arc::new(AtomicBool::new(false));
        let (worker_arm, worker_delayed) = (Arc::clone(&arm), Arc::clone(&delayed));
        thread::spawn(move || {
            let _ = forward(listener, destination, &worker_arm, &worker_delayed);
        });
        Ok(Self {
            address,
            arm,
            delayed,
        })
    }

    pub(super) const fn address(&self) -> SocketAddr {
        self.address
    }

    pub(super) fn delay_next_read(&self) {
        self.arm.store(true, Ordering::Release);
    }

    pub(super) fn delayed_read(&self) -> bool {
        self.delayed.load(Ordering::Acquire)
    }
}

fn forward(
    listener: TcpListener,
    destination: SocketAddrV4,
    arm: &AtomicBool,
    delayed: &AtomicBool,
) -> io::Result<()> {
    let (mut client, _) = listener.accept()?;
    let mut host = TcpStream::connect(destination)?;
    client.set_nodelay(true)?;
    host.set_nodelay(true)?;
    let (mut upstream, mut upstream_host) = (client.try_clone()?, host.try_clone()?);
    thread::spawn(move || {
        let _ = io::copy(&mut upstream, &mut upstream_host);
        let _ = upstream_host.shutdown(Shutdown::Write);
    });

    let mut bytes = [0; 8192];
    loop {
        let length = host.read(&mut bytes)?;
        if length == 0 {
            let _ = client.shutdown(Shutdown::Write);
            return Ok(());
        }
        // The fixture arms this after receiving a complete panel and then
        // sends an AID. The next host record is the solicited Read Modified.
        if bytes[0] == 0xF6 && arm.swap(false, Ordering::AcqRel) {
            delayed.store(true, Ordering::Release);
            thread::sleep(Duration::from_millis(950));
        }
        client.write_all(&bytes[..length])?;
    }
}
