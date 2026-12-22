//! The servers Setup offers by name.
//!
//! They come from the build (`HERMES_SERVERS`) and from `[[servers]]` in my own config, never
//! from a file beside the program: one planted next to it in Downloads could send people to a
//! server that only looks like theirs.

use serde::{Deserialize, Serialize};

use crate::address::HostPort;
use crate::config::ClientConfig;

/// What this build knows, `Name=address` separated by `;`. Whoever builds Hermes for their own
/// people sets their own list; an empty one offers no server by name.
const BUILT_IN: &str = match option_env!("HERMES_SERVERS") {
    Some(list) => list,
    None => "Senko=hermes.senko.tools",
};

/// One `[[servers]]` entry of the config. The address is a domain, an IPv4 or an IPv6 address,
/// with a port or without.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerEntry {
    pub name: String,
    pub address: String,
}

/// A server that can be picked by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownServer {
    pub name: String,
    pub host: HostPort,
}

fn parse_list(list: &str) -> Vec<ServerEntry> {
    list.split(';')
        .filter_map(|item| {
            let (name, address) = item.split_once('=')?;
            Some(ServerEntry {
                name: name.trim().to_owned(),
                address: address.trim().to_owned(),
            })
        })
        .collect()
}

/// The servers to offer: this build's, then the config's own. `portable` says that the config
/// lies beside the program, where its list does not count.
pub fn known(config: &ClientConfig, portable: bool) -> Vec<KnownServer> {
    let own: &[ServerEntry] = if portable { &[] } else { &config.servers };
    merge(parse_list(BUILT_IN), own)
}

fn merge(built_in: Vec<ServerEntry>, own: &[ServerEntry]) -> Vec<KnownServer> {
    let mut out: Vec<KnownServer> = Vec::new();
    for entry in built_in.iter().chain(own) {
        let host = match HostPort::parse(&entry.address) {
            Ok(host) => host,
            Err(err) => {
                tracing::warn!("the server \"{}\" is left out: {err}", entry.name);
                continue;
            }
        };
        if out.iter().any(|s| s.host == host) {
            continue;
        }
        let name = match entry.name.trim() {
            "" => host.display(),
            name => name.to_owned(),
        };
        out.push(KnownServer { name, host });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, address: &str) -> ServerEntry {
        ServerEntry {
            name: name.into(),
            address: address.into(),
        }
    }

    #[test]
    fn the_build_comes_first_and_an_address_is_offered_once() {
        let own = [
            entry("Fake", "HERMES.example.com:7700"),
            entry("Home", "192.168.1.5:7800"),
            entry("Six", "[fd00::1]:7701"),
            entry("", "2001:db8::2"),
            entry("Broken", "no spaces allowed"),
        ];
        let found = merge(parse_list("Ours = hermes.example.com ; ;junk"), &own);
        let shown: Vec<(&str, String)> = found
            .iter()
            .map(|s| (s.name.as_str(), s.host.display()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Ours", "hermes.example.com".to_owned()),
                ("Home", "192.168.1.5:7800".to_owned()),
                ("Six", "[fd00::1]:7701".to_owned()),
                ("[2001:db8::2]", "[2001:db8::2]".to_owned()),
            ]
        );
    }

    #[test]
    fn a_config_beside_the_program_adds_no_servers() {
        let text = "[[servers]]\nname = \"Home\"\naddress = \"10.0.0.2\"\n";
        let loaded = ClientConfig::parse(text).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let has_home = |portable| {
            known(&loaded.config, portable)
                .iter()
                .any(|s| s.name == "Home")
        };
        assert!(has_home(false));
        assert!(!has_home(true));
    }

    #[test]
    fn no_built_in_servers_is_fine() {
        assert!(merge(parse_list(""), &[]).is_empty());
    }
}
