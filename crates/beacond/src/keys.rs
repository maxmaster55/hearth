//! WireGuard keys, the settings file a device imports, and its QR code.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use hearth_proto::net::{Config, Peer};
use qrcode::render::svg;
use qrcode::QrCode;
use rand_core::OsRng;
use x25519_dalek::{PublicKey, StaticSecret};

/// A new private key and its public key, in WireGuard's base64.
pub fn pair() -> (String, String) {
    let secret = StaticSecret::random_from_rng(OsRng);
    let public = PublicKey::from(&secret);
    (
        STANDARD.encode(secret.to_bytes()),
        STANDARD.encode(public.as_bytes()),
    )
}

/// The public key that belongs to a private key, or `None` if it is not one.
pub fn public_of(private_key: &str) -> Option<String> {
    let bytes: [u8; 32] = STANDARD.decode(private_key).ok()?.try_into().ok()?;
    Some(STANDARD.encode(PublicKey::from(&StaticSecret::from(bytes)).as_bytes()))
}

/// The file a device imports to connect home. `endpoint` is the name or
/// address it dials.
pub fn client_file(config: &Config, peer: &Peer, private_key: &str, endpoint: &str) -> String {
    let vpn = &config.vpn;
    // An IPv6 address needs brackets before the port.
    let host = if endpoint.contains(':') {
        format!("[{endpoint}]")
    } else {
        endpoint.to_owned()
    };
    format!(
        "[Interface]\n# {name}\nPrivateKey = {private_key}\nAddress = {address}/32\nDNS = {dns}\n\n\
         [Peer]\nPublicKey = {public}\nEndpoint = {host}:{port}\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n",
        name = peer.name,
        address = peer.address,
        dns = vpn.address,
        public = vpn.public_key,
        port = vpn.port,
    )
}

/// `text` as a QR code in SVG that takes the text colour.
pub fn qr_svg(text: &str) -> Result<String, String> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| format!("cannot make a QR code: {e}"))?;
    Ok(code
        .render()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::key_ok;

    #[test]
    fn keys_are_wireguard_shaped_and_differ() {
        let (private, public) = pair();
        assert!(key_ok(&private) && key_ok(&public));
        assert_ne!(private, public);
        assert_ne!(pair().0, private);
        assert_eq!(public_of(&private), Some(public));
        assert_eq!(public_of("not a key"), None);
    }

    #[test]
    fn a_known_private_key_gives_its_public_key() {
        // RFC 7748, section 6.1: Alice's keys.
        let private: [u8; 32] = [
            0x77, 0x07, 0x6d, 0x0a, 0x73, 0x18, 0xa5, 0x7d, 0x3c, 0x16, 0xc1, 0x72, 0x51, 0xb2,
            0x66, 0x45, 0xdf, 0x4c, 0x2f, 0x87, 0xeb, 0xc0, 0x99, 0x2a, 0xb1, 0x77, 0xfb, 0xa5,
            0x1d, 0xb9, 0x2c, 0x2a,
        ];
        let public = PublicKey::from(&StaticSecret::from(private));
        assert_eq!(
            public.as_bytes()[..4],
            [0x85, 0x20, 0xf0, 0x09],
            "x25519 base-point multiplication"
        );
    }

    #[test]
    fn the_client_file_points_home() {
        let mut config = Config::default();
        config.vpn.public_key = "SERVERPUB=".into();
        let peer = Peer {
            id: 1,
            name: "Phone".into(),
            public_key: "x".into(),
            address: "10.8.0.2".into(),
            enabled: true,
        };
        let file = client_file(&config, &peer, "CLIENTPRIV=", "myhome.example.org");
        assert!(file.contains("PrivateKey = CLIENTPRIV=\nAddress = 10.8.0.2/32\nDNS = 10.8.0.1"));
        assert!(file.contains("PublicKey = SERVERPUB=\nEndpoint = myhome.example.org:51820"));
        assert!(client_file(&config, &peer, "k", "2001:db8::1")
            .contains("Endpoint = [2001:db8::1]:51820"));
        let svg = qr_svg(&file).unwrap();
        assert!(svg.starts_with("<?xml") || svg.starts_with("<svg"));
    }
}
