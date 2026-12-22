//! The network as the WebRTC library sees it.

use std::{
    future::Future,
    io::{self, IoSliceMut},
    net::{SocketAddr, TcpListener, UdpSocket},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};
use webrtc::runtime::{
    AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, RecvMeta, Runtime,
    TokioRuntime, Transmit,
};

type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Tokio, except that a UDP packet that cannot be sent counts as lost on the way. The library gives
/// a relay up for good at the first packet that fails, and that happens while a network changes. A
/// lost packet it sends again, and it gives up by itself what never answers.
#[derive(Debug)]
pub struct Network;

impl Runtime for Network {
    fn wrap_udp_socket(&self, socket: UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        Ok(Arc::new(Lossy(TokioRuntime.wrap_udp_socket(socket)?)))
    }

    fn spawn(&self, future: Later<'static, ()>) -> Box<dyn JoinHandle> {
        TokioRuntime.spawn(future)
    }

    fn spawn_reactor(&self, threads: usize, future: Later<'static, ()>) -> Box<dyn JoinHandle> {
        TokioRuntime.spawn_reactor(threads, future)
    }

    fn wrap_tcp_listener(&self, listener: TcpListener) -> io::Result<Arc<dyn AsyncTcpListener>> {
        TokioRuntime.wrap_tcp_listener(listener)
    }

    fn connect_tcp<'a>(
        &'a self,
        server: SocketAddr,
    ) -> Later<'a, io::Result<Arc<dyn AsyncTcpStream>>> {
        TokioRuntime.connect_tcp(server)
    }

    fn resolve_host<'a>(&'a self, host: &'a str) -> Later<'a, io::Result<Vec<SocketAddr>>> {
        TokioRuntime.resolve_host(host)
    }

    fn now(&self) -> Instant {
        TokioRuntime.now()
    }

    fn sleep(&self, duration: Duration) -> Later<'static, ()> {
        TokioRuntime.sleep(duration)
    }

    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        TokioRuntime.interval(period)
    }

    fn block_on(&self, future: Pin<Box<dyn Future<Output = ()> + '_>>) {
        TokioRuntime.block_on(future);
    }

    fn yield_now(&self) -> Later<'static, ()> {
        TokioRuntime.yield_now()
    }

    fn name(&self) -> &'static str {
        TokioRuntime.name()
    }
}

#[derive(Debug)]
struct Lossy(Arc<dyn AsyncUdpSocket>);

impl AsyncUdpSocket for Lossy {
    fn poll_send(&self, cx: &mut Context<'_>, packet: &Transmit<'_>) -> Poll<io::Result<usize>> {
        self.0.poll_send(cx, packet).map(|sent| {
            sent.or_else(|error| {
                log::trace!("a packet to {} is lost: {error}", packet.destination);
                Ok(packet.contents.len())
            })
        })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        buffers: &mut [IoSliceMut<'_>],
        about: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.0.poll_recv(cx, buffers, about)
    }

    fn max_gso_segments(&self) -> usize {
        self.0.max_gso_segments()
    }

    fn max_gro_segments(&self) -> usize {
        self.0.max_gro_segments()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_packet_that_cannot_be_sent_is_a_lost_one() {
        // Nothing leaves the machine from this address, so the kernel refuses at once.
        let socket = || UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        let elsewhere = SocketAddr::from(([192, 0, 2, 1], 9));
        let plain = TokioRuntime.wrap_udp_socket(socket()).unwrap();
        assert!(plain.send_to(b"lost", elsewhere).await.is_err());

        let ours = Network.wrap_udp_socket(socket()).unwrap();
        assert_eq!(ours.send_to(b"lost", elsewhere).await.unwrap(), 4);
        let near = ours.local_addr().unwrap();
        ours.send_to(b"kept", near).await.unwrap();
        let mut buffer = [0; 8];
        assert_eq!(ours.recv_from(&mut buffer).await.unwrap(), (4, near));
        assert_eq!(&buffer[..4], b"kept");
    }
}
