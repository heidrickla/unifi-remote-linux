//! The account library's way to the network, whichever VPN runs.

use account::Platform;
use rustls::pki_types::CertificateDer;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs, io,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use vpn::Linux;

/// Invented servers, for tests: every name leads to one of them or nowhere.
#[derive(Deserialize)]
struct Servers {
    hosts: BTreeMap<String, SocketAddr>,
    /// Their certificate authority, in base64.
    root: String,
    #[serde(skip)]
    der: Vec<u8>,
}

pub struct Network {
    pub linux: Arc<Linux>,
    /// A split VPN runs, which has a way past itself of its own.
    pub splits: AtomicBool,
    servers: Option<Servers>,
}

impl Network {
    pub fn new(servers: Option<&Path>) -> io::Result<Self> {
        let servers = servers.map(|path| {
            use base64::{Engine, prelude::BASE64_STANDARD};
            let mut servers: Servers = serde_json::from_slice(&fs::read(path)?)?;
            let der = BASE64_STANDARD.decode(&servers.root);
            servers.der = der.map_err(io::Error::other)?;
            Ok::<_, io::Error>(servers)
        });
        Ok(Self {
            linux: Arc::new(Linux::new()),
            splits: AtomicBool::new(false),
            servers: servers.transpose()?,
        })
    }

    fn go(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        if self.splits.load(Ordering::Relaxed) {
            split::connect(host, port, limit)
        } else {
            self.linux.connect(host, port, limit)
        }
    }
}

impl Platform for Network {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        let Some(servers) = &self.servers else {
            return self.go(host, port, limit);
        };
        let there = servers.hosts.get(&format!("{host}:{port}"));
        let there = there.ok_or(io::ErrorKind::ConnectionRefused)?;
        if there.ip().is_loopback() {
            return TcpStream::connect_timeout(there, limit);
        }
        self.go(&there.ip().to_string(), there.port(), limit)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        match self.servers {
            Some(_) => Vec::new(),
            None => self.linux.gateways(),
        }
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        let servers = self.servers.iter();
        servers.map(|servers| servers.der.clone().into()).collect()
    }
}
