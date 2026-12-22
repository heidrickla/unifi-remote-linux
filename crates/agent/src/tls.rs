//! TLS for the relay and for TURN servers that want it. The first key exchange offered is the
//! post-quantum hybrid.

use rustls::{
    ClientConfig, RootCertStore,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};
use std::{io, net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::copy_bidirectional,
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::TlsConnector;

const CONNECT: Duration = Duration::from_secs(10);

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Trusts the public authorities, and one of a test's own when it names its certificate.
pub fn client(own: Option<&Path>) -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    if let Some(own) = own {
        let certificate = CertificateDer::from_pem_file(own).map_err(io::Error::other)?;
        roots.add(certificate).map_err(io::Error::other)?;
    }
    client_trusting(roots).map_err(io::Error::other)
}

fn client_trusting(roots: RootCertStore) -> Result<Arc<ClientConfig>, rustls::Error> {
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// The WebRTC library speaks TURN over plain TCP only. For a `turns:` server it is given an address
/// on this machine, and what it sends there goes on over TLS. The tunnel lives as long as `tasks`.
pub async fn tunnel(
    tasks: &mut JoinSet<()>,
    config: Arc<ClientConfig>,
    host: &str,
    port: u16,
) -> io::Result<SocketAddr> {
    let name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a server name"))?;
    let server = format!("{host}:{port}");
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let connector = TlsConnector::from(config);
    tasks.spawn(async move {
        let mut open = JoinSet::new();
        while let Ok((mut near, _)) = listener.accept().await {
            let (connector, name, server) = (connector.clone(), name.clone(), server.clone());
            open.spawn(async move {
                let connected = timeout(CONNECT, async {
                    let far = TcpStream::connect(&server).await?;
                    far.set_nodelay(true)?;
                    connector.connect(name, far).await
                });
                match connected.await {
                    Ok(Ok(mut far)) => {
                        let _ = near.set_nodelay(true);
                        // Either side closing is how a relayed connection ends.
                        let _ = copy_bidirectional(&mut near, &mut far).await;
                    }
                    Ok(Err(error)) => log::warn!("TURN server {server}: {error}"),
                    Err(_) => log::warn!("TURN server {server} did not answer"),
                }
            });
        }
    });
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{NamedGroup, ServerConfig, pki_types::PrivateKeyDer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

    #[test]
    fn the_hybrid_key_exchange_comes_first() {
        let groups: Vec<_> = provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups[0], NamedGroup::X25519MLKEM768);
    }

    #[tokio::test]
    async fn a_tunnel_carries_bytes_over_tls() {
        let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
        let server = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key)
            .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(Arc::new(server))
                .accept(socket)
                .await
                .unwrap();
            let mut text = [0; 4];
            tls.read_exact(&mut text).await.unwrap();
            text.reverse();
            tls.write_all(&text).await.unwrap();
        });
        let config = client_trusting(roots).unwrap();
        let near = tunnel(&mut tasks, config, "localhost", port).await.unwrap();
        let mut socket = TcpStream::connect(near).await.unwrap();
        socket.write_all(b"ping").await.unwrap();
        let mut text = [0; 4];
        socket.read_exact(&mut text).await.unwrap();
        assert_eq!(&text, b"gnip");
    }
}
