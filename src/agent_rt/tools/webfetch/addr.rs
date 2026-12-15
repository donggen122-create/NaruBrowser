//! Which addresses `webfetch` may connect to (docs/CEF_R12_TOOLS.md, 2.1):
//! the public web only. A page the model read may tell it to fetch an
//! address, so nothing that leads to this computer or into a network behind
//! it is fetched.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

/// The longest address `webfetch` takes, in characters.
pub const MAX_URL_CHARS: usize = 2_048;

pub const INTERNAL_ADDRESS: &str = "이 컴퓨터나 내부 네트워크의 주소는 webfetch로 읽지 않습니다. \
     필요하면 repl로 탭에서 여세요.";
pub const ONLY_HTTP: &str = "Only http and https addresses can be fetched.";
pub const USER_INFO: &str = "An address with a user name or a password is not fetched.";
pub const URL_TOO_LONG: &str = "The address is longer than 2048 characters.";
pub const NOT_A_URL: &str = "The address is not a valid URL.";
pub const NO_HOST: &str = "The address has no host name.";

/// Whether an IPv4 address is one that may be reached from the public web.
pub fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(
        // 0.0.0.0/8: "this network"
        a == 0
        // 10.0.0.0/8: private
        || a == 10
        // 100.64.0.0/10: shared address space of carriers
        || (a == 100 && (b & 0xc0) == 64)
        // 127.0.0.0/8: loopback
        || a == 127
        // 169.254.0.0/16: link local
        || (a == 169 && b == 254)
        // 172.16.0.0/12: private
        || (a == 172 && (b & 0xf0) == 16)
        // 192.0.0.0/24: IETF protocol assignments; 192.0.2.0/24: documentation
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        // 192.88.99.0/24: 6to4 relay anycast (reserved)
        || (a == 192 && b == 88 && c == 99)
        // 192.168.0.0/16: private
        || (a == 192 && b == 168)
        // 198.18.0.0/15: benchmarking
        || (a == 198 && (b & 0xfe) == 18)
        // 198.51.100.0/24 and 203.0.113.0/24: documentation
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        // 224.0.0.0/4: multicast; 240.0.0.0/4: reserved, with the broadcast
        // address 255.255.255.255
        || a >= 224
    )
}

/// Whether an IPv6 address is one that may be reached from the public web.
/// An address that carries an IPv4 address (`::ffff:a.b.c.d`,
/// `64:ff9b::/96`, 6to4) is judged by the IPv4 address it carries.
pub fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // ::/96 holds `::` (unspecified), `::1` (loopback) and the IPv4
    // compatible addresses, which are deprecated.
    if s[..6].iter().all(|&segment| segment == 0) {
        return false;
    }
    let embedded = |high: u16, low: u16| {
        Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
    };
    // ::ffff:0:0/96: IPv4 mapped
    if s[..5].iter().all(|&segment| segment == 0) && s[5] == 0xffff {
        return is_public_v4(embedded(s[6], s[7]));
    }
    // 64:ff9b::/96: NAT64 of the well-known prefix
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6].iter().all(|&segment| segment == 0) {
        return is_public_v4(embedded(s[6], s[7]));
    }
    // 64:ff9b:1::/48: NAT64 for local use
    if s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1 {
        return false;
    }
    // 2002::/16: 6to4, the IPv4 address is in the next 32 bits
    if s[0] == 0x2002 {
        return is_public_v4(embedded(s[1], s[2]));
    }
    // Only global unicast, 2000::/3, is left to reach. fc00::/7 (unique
    // local), fe80::/10 (link local), fec0::/10 (site local), ff00::/8
    // (multicast) and every other reserved block are outside of it.
    if s[0] & 0xe000 != 0x2000 {
        return false;
    }
    !(
        // 2001::/23: IETF protocol assignments (Teredo, benchmarking,
        // ORCHID and more)
        (s[0] == 0x2001 && s[1] < 0x0200)
        // 2001:db8::/32: documentation
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        // 3fff::/20: documentation
        || (s[0] == 0x3fff && s[1] < 0x1000)
    )
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

/// Whether the address of a host is loopback, IPv4 in IPv6 forms included.
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Whether a host name is one that never leaves this computer or its
/// network: `localhost`, `*.localhost`, `*.local`, `*.internal`.
pub fn is_internal_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

/// What a host of an address is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Ip(IpAddr),
    Name(String),
}

/// The rules of 2.1, 1 and 2 that need no look-up: scheme, user and
/// password, length, and a host that is an address or an internal name.
/// `Ok` gives the host with the port. A host that is a name still has to be
/// resolved and every address checked.
pub fn check_url(url: &Url, allow_loopback: bool) -> Result<(Target, u16), String> {
    if url.as_str().chars().count() > MAX_URL_CHARS {
        return Err(URL_TOO_LONG.into());
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ONLY_HTTP.into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(USER_INFO.into());
    }
    let port = url.port_or_known_default().unwrap_or(80);
    match url.host() {
        None => Err(NO_HOST.into()),
        Some(Host::Ipv4(ip)) => check_ip(IpAddr::V4(ip), allow_loopback).map(|ip| (ip, port)),
        Some(Host::Ipv6(ip)) => check_ip(IpAddr::V6(ip), allow_loopback).map(|ip| (ip, port)),
        Some(Host::Domain(name)) => {
            if is_internal_name(name) {
                Err(INTERNAL_ADDRESS.into())
            } else {
                Ok((Target::Name(name.to_ascii_lowercase()), port))
            }
        }
    }
}

fn check_ip(ip: IpAddr, allow_loopback: bool) -> Result<Target, String> {
    if is_public_ip(ip) || (allow_loopback && is_loopback_ip(ip)) {
        Ok(Target::Ip(ip))
    } else {
        Err(INTERNAL_ADDRESS.into())
    }
}

/// Every address a name resolved to must pass; one that does not refuses the
/// whole name.
pub fn check_resolved(addresses: &[IpAddr], allow_loopback: bool) -> Result<(), String> {
    if addresses.is_empty() {
        return Err("The host name has no address.".into());
    }
    for ip in addresses {
        check_ip(*ip, allow_loopback)?;
    }
    Ok(())
}

/// A redirect may not go from `https` down to `http`.
pub fn check_redirect(from: &Url, to: &Url) -> Result<(), String> {
    if from.scheme() == "https" && to.scheme() == "http" {
        return Err("The page redirected from https to http; that is not followed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(text: &str) -> bool {
        is_public_v4(text.parse().unwrap())
    }

    fn v6(text: &str) -> bool {
        is_public_v6(text.parse().unwrap())
    }

    #[test]
    fn every_ipv4_range_of_the_contract_is_refused_and_its_neighbours_pass() {
        // (inside the range, first address outside below, first outside above)
        let refused = [
            ("0.0.0.0", "0.255.255.255"),
            ("0.255.255.255", "0.0.0.0"),
            // 10/8
            ("10.0.0.0", "9.255.255.255"),
            ("10.255.255.255", "11.0.0.0"),
            // 100.64/10
            ("100.64.0.0", "100.63.255.255"),
            ("100.127.255.255", "100.128.0.0"),
            // 127/8
            ("127.0.0.1", "126.255.255.255"),
            ("127.255.255.255", "128.0.0.0"),
            // 169.254/16
            ("169.254.0.1", "169.253.255.255"),
            ("169.254.169.254", "169.255.0.0"),
            // 172.16/12
            ("172.16.0.0", "172.15.255.255"),
            ("172.31.255.255", "172.32.0.0"),
            // 192.168/16
            ("192.168.0.0", "192.167.255.255"),
            ("192.168.255.255", "192.169.0.0"),
            // documentation, protocol assignments, benchmarking, relay
            ("192.0.0.1", "191.255.255.255"),
            ("192.0.2.5", "192.0.3.0"),
            ("192.88.99.1", "192.88.100.0"),
            ("198.18.0.1", "198.17.255.255"),
            ("198.19.255.255", "198.20.0.0"),
            ("198.51.100.7", "198.51.101.0"),
            ("203.0.113.9", "203.0.114.0"),
            // multicast, reserved, broadcast
            ("224.0.0.1", "223.255.255.255"),
            ("239.255.255.250", "223.255.255.255"),
            ("240.0.0.1", "223.255.255.255"),
            ("255.255.255.255", "223.255.255.255"),
        ];
        for (inside, outside) in refused {
            assert!(!v4(inside), "{inside} must be refused");
            // The neighbour is public unless it is in another refused range.
            if !refused.iter().any(|(other, _)| *other == outside) {
                assert!(v4(outside), "{outside} must pass");
            }
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "172.15.0.1",
            "172.32.0.1",
            "100.63.0.1",
            "100.128.0.1",
            "192.0.1.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
        ] {
            assert!(v4(public), "{public} must pass");
        }
    }

    #[test]
    fn every_ipv6_range_of_the_contract_is_refused() {
        for refused in [
            "::",
            "::1",
            "::2",
            // IPv4 compatible
            "::8.8.8.8",
            // unique local fc00::/7
            "fc00::1",
            "fd12:3456:789a::1",
            // link local fe80::/10 and site local fec0::/10
            "fe80::1",
            "febf::1",
            "fec0::1",
            // multicast
            "ff02::1",
            "ff00::",
            // documentation
            "2001:db8::1",
            "3fff::1",
            "3fff:0fff::1",
            // protocol assignments and Teredo
            "2001::1",
            "2001:1::1",
            "2001:2::1",
            "2001:10::1",
            // reserved blocks outside 2000::/3
            "4000::1",
            "100::1",
            "0100::",
            "8000::1",
            // NAT64 for local use
            "64:ff9b:1::1",
        ] {
            assert!(!v6(refused), "{refused} must be refused");
        }
        for public in [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2a00:1450:4001::200e",
            "2001:200::1",
            "3fff:1000::1",
            "3ffe::1",
        ] {
            assert!(v6(public), "{public} must pass");
        }
    }

    #[test]
    fn an_ipv4_inside_an_ipv6_address_is_judged_as_the_ipv4_address() {
        for refused in [
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "::ffff:192.168.0.1",
            "::ffff:169.254.169.254",
            "::ffff:0.0.0.0",
            "::ffff:7f00:1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b::192.168.1.1",
            // 6to4 of a private address
            "2002:7f00:1::1",
            "2002:c0a8:101::",
        ] {
            assert!(!v6(refused), "{refused} must be refused");
        }
        for public in [
            "::ffff:8.8.8.8",
            "::ffff:808:808",
            "64:ff9b::8.8.8.8",
            "2002:808:808::1",
        ] {
            assert!(v6(public), "{public} must pass");
        }
    }

    #[test]
    fn a_loopback_is_found_in_every_form() {
        assert!(is_loopback_ip("127.9.9.9".parse().unwrap()));
        assert!(is_loopback_ip("::1".parse().unwrap()));
        assert!(is_loopback_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_loopback_ip("10.0.0.1".parse().unwrap()));
        assert!(!is_loopback_ip("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn internal_names_are_refused_with_or_without_a_trailing_dot() {
        for name in [
            "localhost",
            "LOCALHOST",
            "localhost.",
            "app.localhost",
            "printer.local",
            "Printer.Local.",
            "db.internal",
            "a.b.internal",
        ] {
            assert!(is_internal_name(name), "{name}");
        }
        for name in [
            "example.com",
            "localhost.example.com",
            "internal.example",
            "mylocal.com",
        ] {
            assert!(!is_internal_name(name), "{name}");
        }
    }

    fn check(text: &str) -> Result<(Target, u16), String> {
        check_url(&Url::parse(text).unwrap(), false)
    }

    #[test]
    fn an_address_is_checked_for_scheme_user_length_and_host() {
        assert_eq!(
            check("https://example.com/a?b#c").unwrap(),
            (Target::Name("example.com".into()), 443)
        );
        assert_eq!(
            check("http://example.com:8080/").unwrap(),
            (Target::Name("example.com".into()), 8080)
        );
        assert_eq!(
            check("http://8.8.8.8/").unwrap(),
            (Target::Ip("8.8.8.8".parse().unwrap()), 80)
        );
        assert_eq!(check("ftp://example.com/").unwrap_err(), ONLY_HTTP);
        assert_eq!(check("file:///C:/x").unwrap_err(), ONLY_HTTP);
        assert_eq!(check("https://user@example.com/").unwrap_err(), USER_INFO);
        assert_eq!(
            check("https://user:pw@example.com/").unwrap_err(),
            USER_INFO
        );
        assert_eq!(check("https://:pw@example.com/").unwrap_err(), USER_INFO);
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS));
        assert_eq!(check(&long).unwrap_err(), URL_TOO_LONG);
        for internal in [
            "http://localhost/",
            "http://localhost:3000/",
            "http://x.local/",
            "http://127.0.0.1/",
            "http://127.1/",
            "http://2130706433/",
            "http://0x7f.0.0.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://[fd00::1]/",
            "http://0.0.0.0/",
        ] {
            assert_eq!(check(internal).unwrap_err(), INTERNAL_ADDRESS, "{internal}");
        }
    }

    #[test]
    fn a_name_resolving_to_several_addresses_needs_all_of_them_public() {
        let ips =
            |list: &[&str]| -> Vec<IpAddr> { list.iter().map(|ip| ip.parse().unwrap()).collect() };
        assert!(check_resolved(&ips(&["93.184.216.34", "2606:2800:220:1::1"]), false).is_ok());
        assert_eq!(
            check_resolved(&ips(&["93.184.216.34", "10.0.0.5"]), false).unwrap_err(),
            INTERNAL_ADDRESS
        );
        assert_eq!(
            check_resolved(&ips(&["::1", "93.184.216.34"]), false).unwrap_err(),
            INTERNAL_ADDRESS
        );
        assert!(check_resolved(&[], false).is_err());
        // The loopback allowance of a test is for loopback only.
        assert!(check_resolved(&ips(&["127.0.0.1"]), true).is_ok());
        assert!(check_resolved(&ips(&["127.0.0.1", "10.0.0.1"]), true).is_err());
    }

    #[test]
    fn a_redirect_may_not_go_from_https_to_http() {
        let https = Url::parse("https://a.example/").unwrap();
        let http = Url::parse("http://a.example/").unwrap();
        assert!(check_redirect(&https, &http).is_err());
        assert!(check_redirect(&http, &https).is_ok());
        assert!(check_redirect(&http, &http).is_ok());
        assert!(check_redirect(&https, &https).is_ok());
    }
}
