//! A resolver that remembers the addresses of the hosts.
//!
//! `ureq` resolves the name of the host for each request, even if it then reuses an open
//! connection. With thousands of requests to the same host, a slow DNS server can take
//! most of the time.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ureq::Error;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::http::uri::{Authority, Scheme};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

/// How long the addresses of a host are used before resolving it again.
const MAX_AGE: Duration = Duration::from_secs(5 * 60);

type Host = (Option<Scheme>, Option<Authority>);

/// Wraps another resolver, keeping its results for [`MAX_AGE`]. Errors are not kept.
#[derive(Debug)]
pub struct CachingResolver<R = DefaultResolver> {
    inner: R,
    max_age: Duration,
    cache: Mutex<HashMap<Host, (Instant, ResolvedSocketAddrs)>>,
}

impl<R> CachingResolver<R> {
    fn new(inner: R, max_age: Duration) -> Self {
        Self {
            inner,
            max_age,
            cache: Mutex::default(),
        }
    }
}

impl Default for CachingResolver {
    fn default() -> Self {
        Self::new(DefaultResolver::default(), MAX_AGE)
    }
}

impl<R: Resolver> Resolver for CachingResolver<R> {
    fn resolve(
        &self,
        uri: &Uri,
        config: &Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, Error> {
        let host = (uri.scheme().cloned(), uri.authority().cloned());
        if let Some((resolved, addresses)) = self.cache.lock().unwrap().get(&host)
            && resolved.elapsed() < self.max_age
        {
            return Ok(addresses.clone());
        }
        // The lock is not held while resolving, so that a lookup that does not respond
        // only blocks the requests that need it for up to their own timeouts.
        let start = Instant::now();
        let addresses = self.inner.resolve(uri, config, timeout)?;
        let elapsed = start.elapsed();
        log::debug!(
            "Resolved {} in {:.3} s.",
            uri.host().unwrap_or_default(),
            elapsed.as_secs_f64()
        );
        self.cache
            .lock()
            .unwrap()
            .insert(host, (Instant::now(), addresses.clone()));
        Ok(addresses)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ureq::Agent;
    use ureq::unversioned::transport::DefaultConnector;

    use super::*;

    /// Counts the lookups. Hosts other than `localhost` are not found.
    #[derive(Debug)]
    struct Counter(Arc<AtomicUsize>);

    impl Resolver for Counter {
        fn resolve(
            &self,
            uri: &Uri,
            _: &Config,
            _: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            if uri.host() != Some("localhost") {
                return Err(Error::HostNotFound);
            }
            let mut addresses = self.empty();
            // Nothing listens on this port, so the requests fail after resolving.
            addresses.push("127.0.0.1:1".parse().unwrap());
            Ok(addresses)
        }
    }

    /// The number of lookups for one request to each URL.
    fn lookups(max_age: Duration, urls: &[&str]) -> usize {
        let count = Arc::new(AtomicUsize::new(0));
        let agent = Agent::with_parts(
            Config::default(),
            DefaultConnector::default(),
            CachingResolver::new(Counter(count.clone()), max_age),
        );
        for url in urls {
            assert!(agent.get(*url).call().is_err());
        }
        count.load(Ordering::SeqCst)
    }

    #[test]
    fn caches_addresses() {
        let same = ["http://localhost:1/a", "http://localhost:1/b"];
        assert_eq!(lookups(MAX_AGE, &same), 1);
        // Expired.
        assert_eq!(lookups(Duration::ZERO, &same), 2);
        // The port is part of the address.
        let ports = ["http://localhost:1/", "http://localhost:2/"];
        assert_eq!(lookups(MAX_AGE, &ports), 2);
        // Errors are not kept.
        assert_eq!(
            lookups(MAX_AGE, &["http://missing/", "http://missing/"]),
            2
        );
    }
}
