//! DNS for an engine pinned to an externally managed interface (e.g. a
//! dedicated internal bridge to an existing Gluetun). Registration happens
//! before engines and network workers start, even if the gateway is down.
use std::{collections::BTreeMap, net::IpAddr};

pub fn validate(entries: &BTreeMap<String, Vec<IpAddr>>) -> Result<(), String> {
    for (device, servers) in entries {
        if device.is_empty()
            || device.len() > 15
            || device == "lo"
            || !device
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(format!(
                "network.interface_dns: invalid interface {device:?}"
            ));
        }
        if servers.is_empty()
            || servers
                .iter()
                .any(|ip| ip.is_unspecified() || ip.is_loopback() || ip.is_multicast())
        {
            return Err(format!(
                "network.interface_dns.{device}: nonempty unicast DNS addresses required"
            ));
        }
    }
    Ok(())
}

pub fn apply(entries: &BTreeMap<String, Vec<IpAddr>>) {
    for (device, servers) in entries {
        typhon_engine::tunneldns::set_servers(device, servers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_empty_or_non_routable_resolvers() {
        for (dev, ips) in [
            ("", vec!["10.0.0.1"]),
            ("lo", vec!["10.0.0.1"]),
            ("hgvpn", vec![]),
            ("hgvpn", vec!["127.0.0.1"]),
            ("hgvpn", vec!["0.0.0.0"]),
            ("hgvpn", vec!["ff02::1"]),
        ] {
            let entries = BTreeMap::from([(
                dev.into(),
                ips.into_iter().map(|s| s.parse().unwrap()).collect(),
            )]);
            assert!(validate(&entries).is_err());
        }
    }

    #[tokio::test]
    async fn registers_external_dns_even_when_device_is_absent_and_never_uses_host() {
        let device = "hvgw-test";
        let entries = BTreeMap::from([(device.into(), vec!["192.0.2.1".parse().unwrap()])]);
        validate(&entries).unwrap();
        apply(&entries);
        assert_eq!(
            typhon_engine::tunneldns::servers(device).unwrap()[0].ip(),
            "192.0.2.1".parse::<IpAddr>().unwrap()
        );
        // localhost would resolve on the host. An absent pinned interface
        // must fail the query instead, without a successful host fallback.
        assert!(typhon_engine::tunneldns::resolve(device, "localhost")
            .await
            .is_err());
        typhon_engine::tunneldns::forget(device);
    }
}
