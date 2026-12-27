//! The devices that may connect directly: the signed-in ones that sent their keys.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use actix_web::{
    HttpRequest, HttpResponse, Resource,
    error::{ErrorBadRequest, ErrorForbidden, ErrorInternalServerError, ErrorServiceUnavailable},
    web,
};
use moosicbox_auth::{DeviceAuth, Principal, SignedIn};
use moosicbox_auth_models::DeviceRights;
use moosicbox_direct_connection::{
    PeerId, SecretKey,
    pairing::{DEVICE_KEY_PATH, DeviceKey, ServerKey},
};
use moosicbox_json_utils::{ParseError, database::ToValue as _};
use switchy_async::sync::{Mutex, watch};
use switchy_database::{
    Database, DatabaseError, Row, config::ConfigDatabase, query::FilterableQuery as _,
};
use thiserror::Error;

const DEVICES_TABLE: &str = "direct_connection_devices";
const KEYS_TABLE: &str = "direct_connection_keys";

/// The answer to a request that names no single device.
const NO_DEVICE: &str = "Only a signed-in device can send its key, and not through the tunnel";

/// Why the keys can't be used.
#[derive(Debug, Error)]
pub enum KeysError {
    /// The keys can't be read or written.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A stored key can't be read.
    #[error("the stored key is invalid")]
    Invalid,
    /// A stored row can't be read.
    #[error(transparent)]
    Parse(#[from] ParseError),
}

/// Why a device's key isn't taken.
#[derive(Debug, Error)]
pub(super) enum RegisterError {
    /// The device was signed out in the meantime.
    #[error("the device isn't signed in")]
    SignedOut,
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// The server's key, and the keys of the devices that may connect.
pub struct Devices {
    db: ConfigDatabase,
    key: SecretKey,
    /// The devices signed in to the server, whether they sent a key or not.
    signed_in: watch::Receiver<BTreeMap<String, DeviceRights>>,
    /// The key of each device, by the device's ID.
    keys: Mutex<BTreeMap<String, PeerId>>,
    /// The keys of the signed-in devices.
    admitted: watch::Sender<BTreeSet<PeerId>>,
    /// Where direct connections arrive, once they do.
    port: OnceLock<u16>,
}

impl Devices {
    /// Loads the keys, making the server's own the first time.
    ///
    /// # Errors
    ///
    /// * [`KeysError::Database`] if the keys can't be read or written
    /// * [`KeysError::Invalid`] or [`KeysError::Parse`] if the server's own key can't be read
    pub async fn load(db: ConfigDatabase, auth: &DeviceAuth) -> Result<Self, KeysError> {
        let key = load_server_key(&db).await?;
        let keys = db
            .select(DEVICES_TABLE)
            .execute(&*db)
            .await?
            .iter()
            .filter_map(|row| {
                // The others can still connect, and this one can send its key again
                load_device_key(row)
                    .inspect_err(|e| log::error!("Skipped a device's key {row:?}: {e}"))
                    .ok()
            })
            .collect();

        let devices = Self {
            db,
            key,
            signed_in: auth.signed_in_devices(),
            keys: Mutex::new(keys),
            admitted: watch::Sender::new(BTreeSet::new()),
            port: OnceLock::new(),
        };
        // Some may have been signed out while direct connections were off
        devices.remove_signed_out().await?;
        Ok(devices)
    }

    /// The server's key.
    pub const fn key(&self) -> &SecretKey {
        &self.key
    }

    /// The keys of the devices that may connect, now and whenever they change.
    pub fn admitted(&self) -> watch::Receiver<BTreeSet<PeerId>> {
        self.admitted.subscribe()
    }

    /// Lets devices know that direct connections arrive on `port`.
    pub fn listening_on(&self, port: u16) {
        let _ = self.port.set(port);
    }

    /// Takes devices' keys away as soon as they're signed out. Never ends.
    pub async fn follow_sign_outs(&self) {
        let mut signed_in = self.signed_in.clone();
        while signed_in.changed().await.is_ok() {
            if let Err(e) = self.remove_signed_out().await {
                // It can't connect anymore. The next start removes the rest
                log::error!("Failed to delete the key of a device that was signed out: {e}");
            }
        }
        std::future::pending::<()>().await;
    }

    /// Admits `device`, a signed-in one that has the secret of `key`, by it from now on, and no
    /// longer by the key it had. If another device had it, that was an earlier sign-in of the same
    /// app.
    pub(super) async fn register(&self, device: &str, key: PeerId) -> Result<(), RegisterError> {
        self.remove_signed_out().await?;

        let mut keys = self.keys.lock().await;
        if keys.get(device) == Some(&key) {
            return Ok(());
        }
        let earlier = keys
            .iter()
            .find(|(_, other)| **other == key)
            .map(|(id, _)| id.clone());
        if let Some(earlier) = &earlier {
            log::info!("Device {device} connects with the key that device {earlier} had");
        }
        // The key moves as a whole or not at all
        let transaction = self.db.begin_transaction().await?;
        let saved = save_key(&*transaction, device, key, earlier.as_deref()).await;
        if let Err(e) = saved {
            transaction.rollback().await?;
            return Err(e.into());
        }
        transaction.commit().await?;
        if let Some(earlier) = earlier {
            keys.remove(&earlier);
        }
        if keys.insert(device.to_string(), key).is_some() {
            log::warn!("Device {device} replaced the key it connects with");
        }
        self.publish(&keys);
        drop(keys);

        // Whoever follows sign-outs may have been here before the key was
        if !self.signed_in.borrow().contains_key(device) {
            self.remove_signed_out().await?;
            return Err(RegisterError::SignedOut);
        }
        Ok(())
    }

    /// Ends the admission of the devices that aren't signed in, then deletes their keys.
    async fn remove_signed_out(&self) -> Result<(), DatabaseError> {
        let mut keys = self.keys.lock().await;
        self.publish(&keys);
        let signed_out = {
            let signed_in = self.signed_in.borrow();
            keys.keys()
                .filter(|id| !signed_in.contains_key(*id))
                .cloned()
                .collect::<Vec<_>>()
        };
        for id in signed_out {
            delete_key(&*self.db, &id).await?;
            keys.remove(&id);
        }
        drop(keys);
        Ok(())
    }

    /// Admits the devices of `keys` that are signed in, and no others.
    fn publish(&self, keys: &BTreeMap<String, PeerId>) {
        let signed_in = self.signed_in.borrow().clone();
        let admitted = keys
            .iter()
            .filter(|(id, _)| signed_in.contains_key(*id))
            .map(|(_, key)| *key)
            .collect::<BTreeSet<_>>();
        self.admitted.send_if_modified(|current| {
            let changed = *current != admitted;
            *current = admitted;
            changed
        });
    }
}

/// Stores the key of `device`, taking it away from the `earlier` device that had it.
async fn save_key(
    db: &dyn Database,
    device: &str,
    key: PeerId,
    earlier: Option<&str>,
) -> Result<(), DatabaseError> {
    if let Some(earlier) = earlier {
        delete_key(db, earlier).await?;
    }
    db.upsert(DEVICES_TABLE)
        .value("device_id", device)
        .value("public_key", key.to_string())
        .where_eq("device_id", device)
        .execute(db)
        .await?;
    Ok(())
}

/// Deletes the stored key of `device`.
async fn delete_key(db: &dyn Database, device: &str) -> Result<(), DatabaseError> {
    db.delete(DEVICES_TABLE)
        .where_eq("device_id", device)
        .execute(db)
        .await?;
    Ok(())
}

/// A device's ID and its key from its row in the database.
fn load_device_key(row: &Row) -> Result<(String, PeerId), KeysError> {
    let key: String = row.to_value("public_key")?;
    let key = key.parse().map_err(|_| KeysError::Invalid)?;
    Ok((row.to_value("device_id")?, key))
}

/// The server's key from the database, or a new one if there is none.
async fn load_server_key(db: &ConfigDatabase) -> Result<SecretKey, KeysError> {
    if let Some(row) = db.select(KEYS_TABLE).execute_first(&**db).await? {
        let stored: String = row.to_value("secret_key")?;
        let mut key = [0; 32];
        hex::decode_to_slice(stored, &mut key).map_err(|_| KeysError::Invalid)?;
        return Ok(SecretKey::from_bytes(&key));
    }

    let key = SecretKey::generate();
    db.insert(KEYS_TABLE)
        .value("secret_key", hex::encode(key.to_bytes()))
        .execute(&**db)
        .await?;
    Ok(key)
}

/// The endpoint that signed-in devices send their keys to. It takes none unless the app has
/// [`Devices`].
pub fn device_key_resource() -> Resource {
    web::resource(DEVICE_KEY_PATH).route(web::put().to(register_device_key_endpoint))
}

/// Exchanges the keys of the signed-in device and the server.
///
/// # Errors
///
/// * If the request isn't from a signed-in device
/// * If the device doesn't prove that it has the secret key
/// * If the server takes no direct connections at the moment
/// * If the key can't be saved
async fn register_device_key_endpoint(
    SignedIn(principal): SignedIn,
    body: web::Json<DeviceKey>,
    request: HttpRequest,
) -> actix_web::Result<HttpResponse> {
    // Others are no single device that could be signed out to take the key away again, such as
    // everyone who shares a magic link's access token. The tunnel's requests don't say which device
    // they're from
    let Principal::Device(device) = principal else {
        return Err(ErrorForbidden(NO_DEVICE));
    };
    let device = device.as_str();
    let (devices, port) = request
        .app_data::<web::Data<Devices>>()
        .and_then(|devices| Some((devices, *devices.port.get()?)))
        .ok_or_else(|| ErrorServiceUnavailable("The server takes no direct connections"))?;

    if !body.belongs_to(device) {
        return Err(ErrorBadRequest(
            "The signature isn't this device's, with this key",
        ));
    }

    devices
        .register(device, body.public_key)
        .await
        .map_err(|e| match e {
            RegisterError::SignedOut => ErrorForbidden("The device was signed out"),
            RegisterError::Database(e) => {
                log::error!("Failed to save a device's key: {e:?}");
                ErrorInternalServerError("Failed to save the key")
            }
        })?;
    log::info!("Device {device} can connect directly");

    Ok(HttpResponse::Ok().json(ServerKey {
        public_key: devices.key.public(),
        port,
    }))
}

#[cfg(all(test, feature = "sqlite-sqlx"))]
pub mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use actix_web::{
        App,
        http::StatusCode,
        test::{self, TestRequest},
    };
    use moosicbox_auth::PairingOrigin;
    use moosicbox_auth_models::{TokenRequest, TokenResponse};

    use super::*;

    pub async fn db() -> ConfigDatabase {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        ConfigDatabase {
            database: Arc::new(database),
        }
    }

    /// Signs a device in.
    pub async fn sign_in(auth: &DeviceAuth) -> TokenResponse {
        let origin = PairingOrigin {
            address: Some(Ipv4Addr::LOCALHOST.into()),
            local_network: true,
        };
        let pairing = auth.start_pairing("Phone", None, origin).unwrap();
        // The first device needs nobody's approval, and later ones have it here
        let _ = auth.approve(&pairing.user_code, DeviceRights::Full);
        auth.token(&TokenRequest::device_code(pairing.device_code))
            .await
            .unwrap()
    }

    /// Signs a device in, and returns its ID.
    async fn device(auth: &DeviceAuth) -> String {
        sign_in(auth).await.device_id
    }

    fn key() -> PeerId {
        SecretKey::generate().public()
    }

    fn admitted(devices: &Devices) -> BTreeSet<PeerId> {
        devices.admitted().borrow().clone()
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn keys_last_until_their_device_is_signed_out() {
        let db = db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let (phone, laptop) = (device(&auth).await, device(&auth).await);
        let (phone_key, laptop_key) = (key(), key());
        let devices = Devices::load(db.clone(), &auth).await.unwrap();
        assert_eq!(admitted(&devices), BTreeSet::new());

        devices.register(&phone, phone_key).await.unwrap();
        devices.register(&laptop, laptop_key).await.unwrap();
        assert_eq!(admitted(&devices), [phone_key, laptop_key].into());

        // The server starts again, and is known by the same key
        let again = Devices::load(db.clone(), &auth).await.unwrap();
        assert_eq!(again.key().public(), devices.key().public());
        assert_eq!(admitted(&again), [phone_key, laptop_key].into());

        // Signed out while direct connections are off
        auth.revoke_device(&phone).await.unwrap();
        let again = Devices::load(db.clone(), &auth).await.unwrap();
        assert_eq!(admitted(&again), [laptop_key].into());
        assert_eq!(
            db.select(DEVICES_TABLE).execute(&*db).await.unwrap().len(),
            1
        );
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_key_belongs_to_one_device() {
        let db = db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let (phone, laptop) = (device(&auth).await, device(&auth).await);
        let devices = Devices::load(db, &auth).await.unwrap();
        let (first, second) = (key(), key());

        devices.register(&phone, first).await.unwrap();
        devices.register(&phone, first).await.unwrap();

        // A device has one key, so its former one is free
        devices.register(&phone, second).await.unwrap();
        assert_eq!(admitted(&devices), [second].into());
        devices.register(&laptop, first).await.unwrap();
        assert_eq!(admitted(&devices), [first, second].into());

        // The app of the phone signed in again and kept its key
        let again = device(&auth).await;
        devices.register(&again, second).await.unwrap();
        assert_eq!(admitted(&devices), [first, second].into());
        devices.remove_signed_out().await.unwrap();
        auth.revoke_device(&phone).await.unwrap();
        devices.remove_signed_out().await.unwrap();
        assert_eq!(admitted(&devices), [first, second].into());
        auth.revoke_device(&again).await.unwrap();
        devices.remove_signed_out().await.unwrap();
        assert_eq!(admitted(&devices), [first].into());
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_key_that_cannot_be_moved_stays_where_it_was() {
        let db = db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let (phone, again) = (device(&auth).await, device(&auth).await);
        let devices = Devices::load(db.clone(), &auth).await.unwrap();
        let key = key();
        devices.register(&phone, key).await.unwrap();
        // The key is taken from the phone before this
        db.exec_raw(&format!(
            "CREATE TRIGGER full BEFORE INSERT ON {DEVICES_TABLE} \
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END"
        ))
        .await
        .unwrap();

        assert!(matches!(
            devices.register(&again, key).await,
            Err(RegisterError::Database(_))
        ));

        let loaded = Devices::load(db, &auth).await.unwrap();
        for devices in [devices, loaded] {
            assert_eq!(
                *devices.keys.lock().await,
                BTreeMap::from([(phone.clone(), key)])
            );
            assert_eq!(admitted(&devices), [key].into());
        }
    }

    #[test_log::test(actix_web::test)]
    async fn who_is_no_single_device_cannot_send_a_key() {
        let db = db().await;
        db.insert("client_access_tokens")
            .value("token", "shared")
            .value("client_id", "client")
            .execute(&*db)
            .await
            .unwrap();
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let phone = sign_in(&auth).await;
        let listed = auth.devices(None).await.unwrap().devices;
        let shared = listed.into_iter().find(|device| device.shared).unwrap().id;
        let devices = web::Data::new(Devices::load(db, &auth).await.unwrap());
        devices.listening_on(8000);
        let app = test::init_service(
            App::new()
                .app_data(devices.clone())
                .service(device_key_resource())
                .wrap(crate::rights::middleware(auth.clone())),
        )
        .await;
        let secret = SecretKey::generate();
        let put = |id: &str| {
            TestRequest::put()
                .uri(DEVICE_KEY_PATH)
                .set_json(DeviceKey::new(&secret, id))
        };
        let bearer = |token: &str| ("authorization", format!("Bearer {token}"));

        let [internal, full] = moosicbox_auth::internal_headers(DeviceRights::Full).unwrap();
        for request in [
            put(&shared).insert_header(bearer("shared")),
            // As the tunnel passes one on
            put(&phone.device_id)
                .insert_header(internal)
                .insert_header(full),
        ] {
            let response = test::call_service(&app, request.to_request()).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(test::read_body(response).await, NO_DEVICE);
        }
        assert_eq!(admitted(&devices), BTreeSet::new());

        let request = put(&phone.device_id).insert_header(bearer(&phone.access_token));
        let response = test::call_service(&app, request.to_request()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(admitted(&devices), [secret.public()].into());
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_key_that_cannot_be_read_stops_only_its_device() {
        let db = db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let (phone, laptop) = (device(&auth).await, device(&auth).await);
        let laptop_key = key();
        for (device, key) in [(&phone, "broken"), (&laptop, &laptop_key.to_string())] {
            db.insert(DEVICES_TABLE)
                .value("device_id", device.as_str())
                .value("public_key", key)
                .execute(&*db)
                .await
                .unwrap();
        }

        let devices = Devices::load(db, &auth).await.unwrap();
        assert_eq!(admitted(&devices), [laptop_key].into());

        let phone_key = key();
        devices.register(&phone, phone_key).await.unwrap();
        assert_eq!(admitted(&devices), [phone_key, laptop_key].into());
    }

    #[test_log::test(switchy_async::test(real_time))]
    async fn a_device_that_is_signed_out_meanwhile_is_not_admitted() {
        let db = db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let _full = device(&auth).await;
        let phone = device(&auth).await;
        let devices = Devices::load(db.clone(), &auth).await.unwrap();

        // Its request was let in just before
        auth.revoke_device(&phone).await.unwrap();

        assert!(matches!(
            devices.register(&phone, key()).await,
            Err(RegisterError::SignedOut)
        ));
        assert_eq!(admitted(&devices), BTreeSet::new());
        let stored = db.select(DEVICES_TABLE).execute(&*db).await.unwrap();
        assert_eq!(stored.len(), 0);
    }
}
