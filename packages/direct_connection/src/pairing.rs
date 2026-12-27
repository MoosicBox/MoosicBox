//! How a device and a server get to know each other's keys.
//!
//! A device that is signed in to the server sends its public key to [`DEVICE_KEY_PATH`] and gets
//! the server's. From then on the server lets it connect directly, until it's signed out.
//!
//! It has to reach the server itself for that, such as on its home network. A request through the
//! tunnel doesn't say which device it's from.
//!
//! A device makes a separate key for each server. The signature doesn't say which server it's for,
//! so with a shared key, one server's operator could use it to register that key at another.

use serde::{Deserialize, Serialize};
use switchy_p2p::{PeerId, SecretKey, Signature};

/// Where a signed-in device `PUT`s its [`DeviceKey`], relative to the server's API URL. The answer
/// is a [`ServerKey`].
pub const DEVICE_KEY_PATH: &str = "/direct-connection/device-key";

/// What a device's signature is for, so that it's of no use elsewhere.
const PROOF: &[u8] = b"moosicbox direct connection device key\0";

/// The key a device connects with, and the proof that it's the device's own. The key is for this
/// server only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceKey {
    /// The device's public key.
    pub public_key: PeerId,
    /// The device's ID on the server, signed with its secret key, as 128 hex digits.
    pub signature: String,
}

impl DeviceKey {
    /// The public key of `key`, for the device with the ID `device_id` on the server.
    #[must_use]
    pub fn new(key: &SecretKey, device_id: &str) -> Self {
        Self {
            public_key: key.public(),
            signature: hex::encode(key.sign(&proof(device_id)).0),
        }
    }

    /// Whether the device with the ID `device_id` has the secret key.
    #[must_use]
    pub fn belongs_to(&self, device_id: &str) -> bool {
        let mut signature = [0; 64];
        hex::decode_to_slice(&self.signature, &mut signature).is_ok()
            && self
                .public_key
                .verify(&proof(device_id), &Signature(signature))
    }
}

fn proof(device_id: &str) -> Vec<u8> {
    [PROOF, device_id.as_bytes()].concat()
}

/// What a device needs to connect to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerKey {
    /// The server's public key, which stays the same.
    pub public_key: PeerId,
    /// The UDP port the server takes direct connections on.
    pub port: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_only_good_for_the_device_that_has_its_secret() {
        let (phone, laptop) = (SecretKey::generate(), SecretKey::generate());
        let sent = DeviceKey::new(&phone, "phone");
        assert!(sent.belongs_to("phone"));

        assert!(!sent.belongs_to("laptop"));
        let taken = DeviceKey {
            public_key: phone.public(),
            ..DeviceKey::new(&laptop, "laptop")
        };
        assert!(!taken.belongs_to("laptop"));
        let unsigned = DeviceKey {
            signature: String::new(),
            ..sent
        };
        assert!(!unsigned.belongs_to("phone"));
    }
}
