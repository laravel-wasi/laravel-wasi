//! What a guest may reach: everything (`--network`), the hosts in `[outbound].allowed_hosts`, or
//! nothing.
//!
//! Sockets see addresses, not names, so the host does the guest's name lookups itself: a name in
//! the allow-list resolves, and the addresses it resolved to may be connected to on that entry's
//! port, by that instance. Any other name fails to resolve. An IP address in the allow-list may be
//! connected to directly. Requests through `wasi:http`'s outgoing handler are checked by scheme,
//! name and port.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use laravel_wasi_manifest::AllowedHost;
use wasmtime::component::{Linker, Resource, ResourceType};
use wasmtime_wasi::p2::bindings::sockets::network::{ErrorCode, IpAddress};
use wasmtime_wasi::p2::{DynPollable, Network, Pollable, subscribe};
use wasmtime_wasi::sockets::SocketAddrUse;
use wasmtime_wasi_http::{RequestOptions, WasiBody, WasiHttpHooks};

use crate::Guest;

/// The `wasi:sockets` version `wasmtime_wasi` links, whose name lookup the host replaces. A guest
/// importing any 0.2 version is linked to it.
const IP_NAME_LOOKUP: &str = "wasi:sockets/ip-name-lookup@0.2.12";

/// What one instance may reach, and the addresses its lookups have granted it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reach {
    open: bool,
    hosts: Arc<[AllowedHost]>,
    granted: Arc<Mutex<HashMap<IpAddr, BTreeSet<u16>>>>,
}

impl Reach {
    pub(crate) fn new(open: bool, hosts: Arc<[AllowedHost]>) -> Self {
        Self {
            open,
            hosts,
            granted: Arc::default(),
        }
    }

    /// Whether the guest may open sockets at all.
    pub(crate) fn any(&self) -> bool {
        self.open || !self.hosts.is_empty()
    }

    pub(crate) fn allows(&self, addr: SocketAddr, using: SocketAddrUse) -> bool {
        if self.open {
            return true;
        }
        match using {
            SocketAddrUse::TcpConnect => {
                let ip = addr.ip().to_canonical();
                self.hosts.iter().any(|host| {
                    host.port == addr.port()
                        && host
                            .host
                            .parse::<IpAddr>()
                            .is_ok_and(|a| a.to_canonical() == ip)
                }) || self
                    .granted
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&ip)
                    .is_some_and(|ports| ports.contains(&addr.port()))
            }
            // `connect` binds the socket to the wildcard address first.
            SocketAddrUse::TcpBind => addr.ip().is_unspecified() && addr.port() == 0,
            _ => false,
        }
    }

    /// Resolves `name` for the guest, if it may reach it, and grants the addresses it resolves to.
    async fn resolve(&self, name: &str) -> Result<Vec<IpAddr>, ErrorCode> {
        let literal = name
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'))
            .unwrap_or(name);
        if let Ok(ip) = literal.parse::<IpAddr>() {
            return Ok(vec![ip.to_canonical()]);
        }
        // An absolute name, ending in `.`, is looked up as written, so no search domain is added.
        let key = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
        let ports: BTreeSet<u16> = self
            .hosts
            .iter()
            .filter(|host| host.matches(&key))
            .map(|host| host.port)
            .collect();
        if !self.open && ports.is_empty() {
            tracing::debug!("refused to resolve `{name}`: it is not in [outbound].allowed_hosts");
            return Err(ErrorCode::PermanentResolverFailure);
        }
        let ips: Vec<IpAddr> =
            if name.ends_with('.') && (key == "localhost" || key.ends_with(".localhost")) {
                // A rooted `localhost.` would miss the undotted hosts-file entry. RFC 6761 makes every
                // such name loopback, so it is answered here and never sent to a resolver.
                vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]
            } else {
                tokio::net::lookup_host((name, 0))
                    .await
                    .map_err(|_| ErrorCode::NameUnresolvable)?
                    .map(|addr| addr.ip().to_canonical())
                    .collect()
            };
        let mut granted = self.granted.lock().unwrap_or_else(PoisonError::into_inner);
        for ip in &ips {
            granted.entry(*ip).or_default().extend(&ports);
        }
        Ok(ips)
    }

    fn allows_request(&self, uri: &http::Uri) -> bool {
        if self.open {
            return true;
        }
        let scheme = uri.scheme_str().unwrap_or("https").to_ascii_lowercase();
        let Some(host) = uri.host() else {
            return false;
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        let port = uri.port_u16().or(match scheme.as_str() {
            "http" => Some(80),
            "https" => Some(443),
            _ => None,
        });
        self.hosts.iter().any(|allowed| {
            allowed.scheme == scheme && Some(allowed.port) == port && allowed.matches(&host)
        })
    }
}

impl WasiHttpHooks for Reach {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        options: Option<RequestOptions>,
        fut: Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
    ) -> Box<
        dyn Future<
                Output = Result<
                    (
                        http::Response<WasiBody>,
                        Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
                    ),
                    wasmtime_wasi_http::Error,
                >,
            > + Send,
    > {
        drop(fut);
        if !self.allows_request(request.uri()) {
            tracing::debug!(
                "refused a request to `{}`: it is not in [outbound].allowed_hosts",
                request.uri()
            );
            return Box::new(async { Err(wasmtime_wasi_http::Error::HttpRequestDenied) });
        }
        Box::new(async move {
            let (response, io) = wasmtime_wasi_http::default_send_request(request, options).await?;
            Ok((
                response.map(http_body_util::BodyExt::boxed_unsync),
                Box::new(io) as Box<dyn Future<Output = _> + Send>,
            ))
        })
    }
}

/// The addresses a name resolved to, handed out one at a time.
struct Resolved(std::vec::IntoIter<IpAddr>);

#[wasmtime_wasi::async_trait]
impl Pollable for Resolved {
    async fn ready(&mut self) {}
}

/// Replaces `wasmtime_wasi`'s `wasi:sockets/ip-name-lookup` with one that asks [`Reach`].
pub(crate) fn add_to_linker(linker: &mut Linker<Guest>) -> wasmtime::Result<()> {
    linker.allow_shadowing(true);
    let mut instance = linker.instance(IP_NAME_LOOKUP)?;
    instance.resource(
        "resolve-address-stream",
        ResourceType::host::<Resolved>(),
        |mut store, rep| {
            store
                .data_mut()
                .table
                .delete(Resource::<Resolved>::new_own(rep))?;
            Ok(())
        },
    )?;
    instance.func_wrap_async(
        "resolve-addresses",
        |mut store, (network, name): (Resource<Network>, String)| {
            Box::new(async move {
                let guest = store.data_mut();
                guest.table.get(&network)?;
                let reach = guest.reach.clone();
                let resolved = match reach.resolve(&name).await {
                    Ok(ips) => Ok(store.data_mut().table.push(Resolved(ips.into_iter()))?),
                    Err(error) => Err(error),
                };
                Ok((resolved,))
            })
        },
    )?;
    instance.func_wrap(
        "[method]resolve-address-stream.resolve-next-address",
        |mut store, (stream,): (Resource<Resolved>,)| {
            let next = store.data_mut().table.get_mut(&stream)?.0.next();
            Ok((Ok::<_, ErrorCode>(next.map(IpAddress::from)),))
        },
    )?;
    instance.func_wrap(
        "[method]resolve-address-stream.subscribe",
        |mut store, (stream,): (Resource<Resolved>,)| {
            let pollable: Resource<DynPollable> = subscribe(&mut store.data_mut().table, stream)?;
            Ok((pollable,))
        },
    )?;
    linker.allow_shadowing(false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reach(hosts: &[&str]) -> Reach {
        let hosts: Vec<_> = hosts
            .iter()
            .map(|host| AllowedHost::parse(host).unwrap())
            .collect();
        Reach::new(false, hosts.into())
    }

    #[tokio::test]
    async fn only_allowed_names_resolve_and_only_on_their_ports() {
        let reach = reach(&["postgres://localhost", "https://*.example.com"]);
        let ips = reach.resolve("LOCALHOST").await.unwrap();
        assert!(!ips.is_empty());
        let ip = ips[0];
        assert!(reach.allows(SocketAddr::new(ip, 5432), SocketAddrUse::TcpConnect));
        assert!(!reach.allows(SocketAddr::new(ip, 5433), SocketAddrUse::TcpConnect));
        assert!(matches!(
            reach.resolve("example.org").await,
            Err(ErrorCode::PermanentResolverFailure)
        ));
        // A rooted localhost is loopback without a lookup, on the listed ports only.
        let rooted = reach.resolve("localhost.").await.unwrap();
        assert_eq!(
            rooted,
            [
                IpAddr::from(Ipv4Addr::LOCALHOST),
                IpAddr::from(Ipv6Addr::LOCALHOST)
            ]
        );
        assert!(reach.allows("[::1]:5432".parse().unwrap(), SocketAddrUse::TcpConnect));
        assert!(!reach.allows("[::1]:5433".parse().unwrap(), SocketAddrUse::TcpConnect));
        assert!(matches!(
            reach.resolve("db.localhost.").await,
            Err(ErrorCode::PermanentResolverFailure)
        ));
        // Another instance has resolved nothing.
        let other = Reach::new(false, Arc::clone(&reach.hosts));
        assert!(!other.allows(SocketAddr::new(ip, 5432), SocketAddrUse::TcpConnect));
    }

    #[test]
    fn addresses_in_the_list_are_reachable_directly_and_nothing_listens() {
        let reach = reach(&["tcp://127.0.0.1:55435", "redis://[::1]"]);
        let connect = |addr: &str| reach.allows(addr.parse().unwrap(), SocketAddrUse::TcpConnect);
        assert!(connect("127.0.0.1:55435") && connect("[::ffff:127.0.0.1]:55435"));
        assert!(connect("[::1]:6379"));
        assert!(!connect("127.0.0.1:55436") && !connect("10.0.0.1:55435"));
        assert!(reach.allows("0.0.0.0:0".parse().unwrap(), SocketAddrUse::TcpBind));
        assert!(!reach.allows("0.0.0.0:8080".parse().unwrap(), SocketAddrUse::TcpBind));
        assert!(!reach.allows("0.0.0.0:0".parse().unwrap(), SocketAddrUse::TcpListen));
        assert!(!reach.allows("127.0.0.1:55435".parse().unwrap(), SocketAddrUse::UdpSend));
    }

    #[test]
    fn requests_match_scheme_name_and_port() {
        let reach = reach(&["https://api.resend.com", "http://*.internal:8080"]);
        let allows = |uri: &str| reach.allows_request(&uri.parse().unwrap());
        assert!(allows("https://api.resend.com/emails") && allows("https://API.resend.com:443/"));
        assert!(allows("http://a.internal:8080/"));
        assert!(!allows("http://api.resend.com/") && !allows("https://api.resend.com:8443/"));
        assert!(!allows("https://resend.com/") && !allows("http://internal:8080/"));
        assert!(Reach::new(true, Arc::from([])).allows_request(&"http://any/".parse().unwrap()));
        let literal = super::tests::reach(&["http://[0:0:0:0:0:0:0:1]:8080", "http://10.0.0.5"]);
        let allows = |uri: &str| literal.allows_request(&uri.parse().unwrap());
        assert!(allows("http://[::1]:8080/") && allows("http://[0::0001]:8080/"));
        assert!(allows("http://[::ffff:10.0.0.5]/") && !allows("http://[::2]:8080/"));
    }
}
