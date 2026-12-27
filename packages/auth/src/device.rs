//! Device sign-in: pairing, tokens and signed-in devices.
//!
//! # Pairing
//!
//! A new device asks to pair ([`DeviceAuth::start_pairing`]) and gets a
//! secret device code and a short user code. It shows the user code and asks
//! for tokens with the device code every few seconds ([`DeviceAuth::poll`])
//! while someone approves it from a device that's already signed in
//! ([`DeviceAuth::approve`]), checking the code it shows matches. This is the
//! OAuth 2.0 Device Authorization Grant (RFC 8628).
//!
//! The server's first device needs no approval: while no device is signed in,
//! a device on the server's own network becomes its owner as soon as it
//! asks.
//!
//! The one-time setup code the server logs signs a device in from anywhere,
//! also once other devices are signed in: a server can't tell when those are
//! lost.
//!
//! A magic link, made by a device that's already signed in or by the server
//! program's `sign-in-link` command, signs a new device in without a code
//! ([`DeviceAuth::sign_in`]).
//!
//! # Tokens
//!
//! Access tokens are PASETO `v4.public` tokens: Ed25519 signatures over a
//! small JSON body naming the device, valid for [`ACCESS_TOKEN_TTL`]. PASETO
//! was picked over JWT because a token can't choose its own algorithm: `v4`
//! always means Ed25519, so there's no `alg` header to downgrade or confuse,
//! and no algorithm list to get wrong. The signing key never leaves the
//! server's config database.
//!
//! Refresh tokens are 256 random bits, kept only as SHA-256 hashes. Each one
//! works once: [`DeviceAuth::refresh`] marks it used and hands out a new one.
//! A used refresh token coming back means two copies exist, so the device is
//! signed out ([`DeviceAuth::revoke_device`]) and has to pair again.
//!
//! The one exception is a device that never got the answer to its last
//! refresh, such as when its connection dropped: for [`REFRESH_REUSE_GRACE`]
//! after a refresh, the token it used still works once more if nothing has
//! been refreshed since. The tokens the lost answer carried are marked used
//! instead of dropped, so if they were real after all (and the retry was a
//! copy), using them later still signs the device out.
//!
//! # Media addresses
//!
//! A `UPnP` renderer can only fetch the address it's given, so it can't sign
//! in. [`DeviceAuth::sign_media_url`] adds a token to that address, which is
//! good for reading that one file for [`MEDIA_URL_TTL`] and nothing else: the
//! signature covers the whole address.
//!
//! # Rights
//!
//! Each device has its [`DeviceRights`], which are chosen when it's approved
//! and can be changed later ([`DeviceAuth::set_device_rights`]). A device that
//! signs in without one approving it, with a setup code or a magic link, has
//! full rights, and so has every device from before there were rights. The
//! server always keeps a device with full rights, which the others are managed
//! from, unless its sign-in expires.
//!
//! The rights only count while the server requires sign-in, except for what
//! needs a signed-in device even then: otherwise, a device could do more by
//! not signing in.
//!
//! # Signing out
//!
//! Signing a device out or changing its rights takes effect at once: the
//! server keeps the signed-in devices and their rights in memory and checks
//! every access token against them. What's still open, such as a `WebSocket`,
//! is checked with [`DeviceAuth::still_allows`]. It outlives the access token
//! that it was opened with, which only says who it's from.
//!
//! A sign-in expires once its device asked for no new tokens for
//! [`REFRESH_TOKEN_TTL`] ([`DeviceAuth::end_expired_sign_ins`]), also that of
//! the last device with full rights. The others keep the rights they have, so
//! only the setup code or a link from `sign-in-link` gives full rights again.
//!
//! Magic tokens that nobody used are deleted when a device with full rights is
//! signed out or loses them, since it may have made them.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use moosicbox_auth_models::{
    DEVICE_CODE_GRANT_TYPE, Device, DeviceAuthorizationResponse, DeviceRights, Devices,
    PendingDevice, REFRESH_TOKEN_GRANT_TYPE, TokenErrorCode, TokenRequest, TokenResponse,
};
use moosicbox_json_utils::{ParseError, database::DatabaseFetchError, database::ToValue as _};
use pasetors::{
    Public,
    keys::{AsymmetricKeyPair, AsymmetricPublicKey, AsymmetricSecretKey, Generate as _},
    token::UntrustedToken,
    version4::{PublicToken, V4},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use switchy_async::sync::watch;
use switchy_database::{
    DatabaseError, DatabaseValue, config::ConfigDatabase, query::FilterableQuery,
};
use thiserror::Error;

/// How long an access token works for.
pub const ACCESS_TOKEN_TTL: Duration = Duration::from_hours(1);

/// How long a refresh token works for if it isn't used. Every refresh hands
/// out a new one, so a device that's used at least this often stays signed
/// in.
pub const REFRESH_TOKEN_TTL: Duration = Duration::from_hours(90 * 24);

/// How long after a refresh the refresh token used for it still works once
/// more, for a device that never got the answer. See the [module docs](self).
pub const REFRESH_REUSE_GRACE: Duration = Duration::from_mins(2);

/// How long a signed media address works for. A renderer fetches it again when
/// it seeks or plays on after a pause.
pub const MEDIA_URL_TTL: Duration = Duration::from_hours(12);

/// The query parameter with the token of a signed media address.
const MEDIA_TOKEN_PARAM: &str = "mediaToken";

/// What the paths of the files that media addresses can be signed for start
/// with.
const MEDIA_PATH_PREFIX: &str = "/files/";

/// How long a pairing request waits to be approved.
pub const PAIRING_TTL: Duration = Duration::from_mins(10);

/// How many seconds a new device waits between asking for its tokens, to
/// start with. Asking sooner adds 5 seconds ([`TokenErrorCode::SlowDown`]).
pub const POLL_INTERVAL_SECS: u64 = 3;

/// How many pairing requests can wait at once.
pub const MAX_PENDING_PAIRINGS: usize = 20;

/// How many pairing requests can wait at once from one address.
pub const MAX_PENDING_PAIRINGS_PER_ADDRESS: usize = 3;

/// How many wrong setup codes the server takes before it makes (and logs) a
/// new one and stops taking setup codes for [`SETUP_CODE_LOCKOUT`].
pub const MAX_SETUP_CODE_ATTEMPTS: u32 = 5;

/// How long the server stops taking setup codes after too many wrong ones,
/// so they can't be guessed quickly.
pub const SETUP_CODE_LOCKOUT: Duration = Duration::from_mins(1);

/// How many characters a device's name can have.
const MAX_NAME_LENGTH: usize = 64;

/// The letters user codes and setup codes are made of: consonants only, so
/// they can't spell words, without vowels or look-alikes. Eight of them give
/// about 34.5 bits.
const CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

/// How many letters user codes and setup codes have.
const CODE_LENGTH: usize = 8;

/// Ties access tokens to this use, so a `v4.public` token signed for anything
/// else with the same key can't stand in for one (PASETO's implicit
/// assertion).
const ACCESS_TOKEN_ASSERTION: &[u8] = b"moosicbox:device-access-token";

/// Ties media tokens to their use, like [`ACCESS_TOKEN_ASSERTION`]. The
/// address follows it.
const MEDIA_TOKEN_ASSERTION: &[u8] = b"moosicbox:media-token:";

/// Errors from device sign-in's storage or key handling.
#[derive(Debug, Error)]
pub enum DeviceAuthError {
    /// A database query failed.
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A database row couldn't be read.
    #[error(transparent)]
    DatabaseFetch(#[from] DatabaseFetchError),
    /// A database value couldn't be read.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// The operating system's random number source failed.
    #[error("The operating system's random number source failed: {0}")]
    Entropy(#[from] std::io::Error),
    /// A signing key or token couldn't be made or read.
    #[error("Token error: {0}")]
    Token(String),
    /// A token's contents couldn't be written.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl From<pasetors::errors::Error> for DeviceAuthError {
    fn from(value: pasetors::errors::Error) -> Self {
        Self::Token(format!("{value:?}"))
    }
}

/// Why a pairing request was turned down.
#[derive(Debug, Error)]
pub enum PairingError {
    /// The device's name is empty or too long.
    #[error("The device needs a name of at most 64 characters")]
    InvalidName,
    /// The setup code isn't the one the server logged.
    #[error("That setup code isn't right")]
    WrongSetupCode,
    /// Too many pairing requests are waiting, or too many wrong setup codes
    /// were given.
    #[error("Too many devices are trying to pair. Try again in a few minutes.")]
    TooManyRequests,
    /// Storage or key handling failed.
    #[error(transparent)]
    DeviceAuth(#[from] DeviceAuthError),
}

/// Why tokens weren't handed out.
#[derive(Debug, Error)]
pub enum TokenError {
    /// The request was turned down, for the reason the code gives.
    #[error("{0:?}")]
    Rejected(TokenErrorCode),
    /// Storage or key handling failed.
    #[error(transparent)]
    DeviceAuth(#[from] DeviceAuthError),
}

impl From<TokenErrorCode> for TokenError {
    fn from(value: TokenErrorCode) -> Self {
        Self::Rejected(value)
    }
}

impl From<DatabaseError> for TokenError {
    fn from(value: DatabaseError) -> Self {
        Self::DeviceAuth(value.into())
    }
}

/// Why a device wasn't signed out, or its rights weren't changed.
#[derive(Debug, Error)]
pub enum DeviceChangeError {
    /// It's the last one with full rights.
    #[error(
        "This is the last device with full rights, which the others are managed from. Give another one full rights first"
    )]
    LastFullDevice,
    /// Storage failed.
    #[error(transparent)]
    DeviceAuth(#[from] DeviceAuthError),
}

/// Who a request comes from, as far as sign-in goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// A signed-in device, by ID.
    Device(String),
    /// Someone with the server's static token.
    StaticToken,
    /// Someone with the server's own access token for the tunnel, which magic
    /// links used to hand out, and still do through the tunnel. Holds its ID
    /// in the list of devices.
    SharedToken(String),
    /// This server itself, such as its tunnel passing on a request the tunnel
    /// server already checked.
    Internal,
    /// Nobody in particular, on a server that doesn't require sign-in.
    Anonymous,
}

impl Principal {
    /// Whether the request carried credentials the server accepted.
    #[must_use]
    pub const fn is_signed_in(&self) -> bool {
        !matches!(self, Self::Anonymous)
    }

    /// The ID in the list of devices, if it's in there.
    #[must_use]
    pub fn device_id(&self) -> Option<&str> {
        match self {
            Self::Device(id) | Self::SharedToken(id) => Some(id),
            _ => None,
        }
    }
}

/// What a request is let in with: who it's from, and what they may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Who the request is from.
    pub principal: Principal,
    /// What they may do.
    pub rights: DeviceRights,
}

/// Where a pairing request comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingOrigin {
    /// The address it came from, when it's known.
    pub address: Option<IpAddr>,
    /// Whether it came straight from the server's own network, rather than
    /// through the tunnel or a proxy.
    pub local_network: bool,
}

impl PairingOrigin {
    /// A request from `address`, which counts as the server's network when
    /// it's a loopback, private or link-local address and `direct` (not passed
    /// on by the tunnel or a proxy).
    #[must_use]
    pub fn new(address: Option<IpAddr>, direct: bool) -> Self {
        Self {
            address,
            local_network: direct && address.is_some_and(is_local_network_address),
        }
    }
}

/// Whether `address` is on the local network: loopback, private (RFC 1918),
/// link-local, or an IPv6 unique local address.
#[must_use]
pub fn is_local_network_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_local_network_address(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairingStatus {
    Pending,
    Approved { owner: bool, rights: DeviceRights },
    Denied,
}

#[derive(Debug, Clone)]
struct Pairing {
    user_code: String,
    name: String,
    address: Option<IpAddr>,
    expires: Duration,
    interval: u64,
    last_poll: Option<Duration>,
    status: PairingStatus,
}

struct SetupCode {
    code: String,
    failures: u32,
    locked_until: Option<Duration>,
}

struct SigningKey {
    secret: AsymmetricSecretKey<V4>,
    public: AsymmetricPublicKey<V4>,
}

struct SigningKeys {
    current: String,
    keys: BTreeMap<String, SigningKey>,
}

#[derive(Serialize, Deserialize)]
struct AccessClaims {
    sub: String,
    iat: u64,
    exp: u64,
}

#[derive(Serialize, Deserialize)]
struct MediaClaims {
    exp: u64,
}

#[derive(Serialize, Deserialize)]
struct AccessFooter {
    kid: String,
}

/// What to do with an access token.
type TokenAction = Box<dyn Fn(&str) + Send + Sync>;

struct Inner {
    db: ConfigDatabase,
    built_in: bool,
    static_token: Option<String>,
    keys: RwLock<SigningKeys>,
    require_sign_in: AtomicBool,
    /// The signed-in devices, and what each may do.
    active_devices: watch::Sender<BTreeMap<String, DeviceRights>>,
    /// Held while a device is signed out, its rights change or expired
    /// sign-ins are looked for, so that two of those at once can't leave none
    /// with full rights, or bring a device back that was just signed out.
    changing_devices: switchy_async::sync::Mutex<()>,
    /// What the shared tokens that were given other rights may do, by ID.
    shared_token_rights: RwLock<BTreeMap<String, DeviceRights>>,
    /// The devices whose sign-in expired, and that nobody signed out.
    expired_devices: RwLock<BTreeSet<String>>,
    /// The IDs of the shared tokens revoked since the server started.
    revoked_shared_tokens: RwLock<BTreeSet<String>>,
    pairings: Mutex<BTreeMap<String, Pairing>>,
    setup_code: Mutex<SetupCode>,
    /// Set while the owner's pairing is being turned into a device, between
    /// leaving the waiting pairings and being signed in.
    signing_in_owner: AtomicBool,
    on_shared_token_revoked: OnceLock<TokenAction>,
}

/// Device sign-in for one server: pairing, tokens and signed-in devices.
///
/// Cloning is cheap and clones share everything.
#[derive(Clone)]
pub struct DeviceAuth {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DeviceAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceAuth")
            .field("require_sign_in", &self.require_sign_in())
            .finish_non_exhaustive()
    }
}

impl DeviceAuth {
    /// Loads device sign-in from the config database, making the signing key
    /// the first time.
    ///
    /// With a `static_token`, the server always requires sign-in and also
    /// takes that token. Without one, it requires sign-in if that was turned
    /// on, or, if it was never chosen, unless the server is `built_in`.
    ///
    /// `built_in` says that the server is built into an app, so only programs
    /// on the same machine reach it. They may then do what elsewhere only
    /// signed-in devices may ([`crate::SignedInOrBuiltIn`]).
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::Database`] or [`DeviceAuthError::DatabaseFetch`]
    ///   if the database can't be read or written
    /// * [`DeviceAuthError::Token`] if a stored signing key is invalid or a
    ///   new one can't be made
    /// * [`DeviceAuthError::Entropy`] if the operating system's random number
    ///   source fails
    pub async fn init(
        db: ConfigDatabase,
        static_token: Option<String>,
        built_in: bool,
    ) -> Result<Self, DeviceAuthError> {
        let keys = load_signing_keys(&db).await?;
        let require_sign_in =
            static_token.is_some() || load_require_sign_in(&db).await?.unwrap_or(!built_in);
        let (active_devices, expired_devices) = load_devices(&db).await?;
        let shared_token_rights = crate::db::get_client_access_tokens(&db)
            .await?
            .iter()
            .map(|shared| (shared_token_id(&shared.token), shared.rights))
            .collect();

        Ok(Self {
            inner: Arc::new(Inner {
                db,
                built_in,
                static_token: static_token.filter(|token| !token.is_empty()),
                keys: RwLock::new(keys),
                require_sign_in: AtomicBool::new(require_sign_in),
                active_devices: watch::Sender::new(active_devices),
                changing_devices: switchy_async::sync::Mutex::new(()),
                shared_token_rights: RwLock::new(shared_token_rights),
                expired_devices: RwLock::new(expired_devices),
                revoked_shared_tokens: RwLock::new(BTreeSet::new()),
                pairings: Mutex::new(BTreeMap::new()),
                setup_code: Mutex::new(SetupCode {
                    code: random_code()?,
                    failures: 0,
                    locked_until: None,
                }),
                signing_in_owner: AtomicBool::new(false),
                on_shared_token_revoked: OnceLock::new(),
            }),
        })
    }

    /// Whether the server is built into an app, so only programs on the same
    /// machine reach it.
    #[must_use]
    pub fn is_built_in(&self) -> bool {
        self.inner.built_in
    }

    /// Whether the server turns away requests that aren't signed in.
    #[must_use]
    pub fn require_sign_in(&self) -> bool {
        self.inner.require_sign_in.load(Ordering::Relaxed)
    }

    /// Turns requiring sign-in on or off. A server with a static token always
    /// requires it.
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::Database`] if the setting can't be saved
    pub async fn set_require_sign_in(&self, require: bool) -> Result<(), DeviceAuthError> {
        let require = require || self.inner.static_token.is_some();
        let db = &self.inner.db;
        db.delete("auth_settings").execute(&**db).await?;
        db.insert("auth_settings")
            .value("require_sign_in", i64::from(require))
            .execute(&**db)
            .await?;
        let was_required = self.inner.require_sign_in.swap(require, Ordering::Relaxed);
        if require && !was_required {
            self.log_setup_code();
        }
        Ok(())
    }

    /// Whether any device is signed in. One whose sign-in expired counts too, until it's signed
    /// out: a server that wasn't used for long mustn't become anyone's.
    #[must_use]
    pub fn has_devices(&self) -> bool {
        !self.inner.active_devices.borrow().is_empty()
            || !read(&self.inner.expired_devices).is_empty()
    }

    /// Ends the sign-in of devices that didn't ask for new tokens for [`REFRESH_TOKEN_TTL`], so
    /// that their refresh tokens expired. They have to sign in again. Until they're signed out,
    /// they stay in the list of devices.
    ///
    /// Devices whose sign-in only looked expired, since the clock was wrong for a while, are signed
    /// in again.
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::Database`] or [`DeviceAuthError::Parse`] if the devices can't be read
    pub async fn end_expired_sign_ins(&self) -> Result<(), DeviceAuthError> {
        let _changing = self.inner.changing_devices.lock().await;
        let (valid, expired) = load_devices(&self.inner.db).await?;
        // Each device is in one of the two at any time, so that `has_devices` stays true
        write(&self.inner.expired_devices).extend(expired.iter().cloned());
        self.inner.active_devices.send_if_modified(|devices| {
            let mut changed = false;
            devices.retain(|id, _| {
                let keep = !expired.contains(id);
                if !keep {
                    log::info!("The sign-in of device {id} expired");
                    changed = true;
                }
                keep
            });
            for (id, rights) in valid {
                devices.entry(id).or_insert_with_key(|id| {
                    log::info!("The sign-in of device {id} is good again");
                    changed = true;
                    rights
                });
            }
            changed
        });
        *write(&self.inner.expired_devices) = expired;
        Ok(())
    }

    /// The IDs of the signed-in devices and what each may do, now and whenever
    /// one signs in, is signed out or gets other rights.
    #[must_use]
    pub fn signed_in_devices(&self) -> watch::Receiver<BTreeMap<String, DeviceRights>> {
        self.inner.active_devices.subscribe()
    }

    fn is_active(&self, device_id: &str) -> bool {
        self.inner.active_devices.borrow().contains_key(device_id)
    }

    /// What `principal` may do by its own rights, or `None` if it isn't let in
    /// anymore.
    fn own_rights(&self, principal: &Principal) -> Option<DeviceRights> {
        match principal {
            Principal::Device(id) => self.inner.active_devices.borrow().get(id).copied(),
            Principal::SharedToken(id) => (!read(&self.inner.revoked_shared_tokens).contains(id))
                .then(|| self.rights_of_shared_token(id)),
            Principal::StaticToken | Principal::Internal => Some(DeviceRights::Full),
            Principal::Anonymous => (!self.require_sign_in()).then_some(DeviceRights::Full),
        }
    }

    /// A shared token has full rights unless it was given others.
    fn rights_of_shared_token(&self, id: &str) -> DeviceRights {
        read(&self.inner.shared_token_rights)
            .get(id)
            .copied()
            .unwrap_or_default()
    }

    /// What whoever has `token`, one of the server's access tokens for the
    /// tunnel, may do by its own rights.
    #[must_use]
    pub fn shared_token_rights(&self, token: &str) -> DeviceRights {
        self.rights_of_shared_token(&shared_token_id(token))
    }

    /// What someone with `rights` may do in effect: everything while the
    /// server doesn't require sign-in, since then anyone may.
    #[must_use]
    pub fn effective(&self, rights: DeviceRights) -> DeviceRights {
        if self.require_sign_in() {
            rights
        } else {
            DeviceRights::Full
        }
    }

    /// Whether a connection opened with `grant`, whose rights are the
    /// [`effective`](Self::effective) ones, may stay open: until its device is
    /// signed out or may do more or less than before, and an anonymous one until
    /// the server requires sign-in.
    #[must_use]
    pub fn still_allows(&self, grant: &Grant) -> bool {
        self.own_rights(&grant.principal)
            .is_some_and(|rights| self.effective(rights) == grant.rights)
    }

    /// Logs the one-time setup code while the server requires sign-in or no
    /// device is signed in, so whoever reads the log can always sign in.
    pub fn log_setup_code(&self) {
        let has_devices = self.has_devices();
        if has_devices && !self.require_sign_in() {
            return;
        }
        let code = format_code(&lock(&self.inner.setup_code).code);
        if has_devices {
            log::info!(
                "To sign a device in without one that's signed in already, use the setup code \
                 {code} or a link from `moosicbox-server sign-in-link`"
            );
        } else {
            log::info!(
                "No devices are signed in to this server yet. The first device to pair from this \
                 server's network becomes its owner. To pair the first device from anywhere \
                 else, use the setup code {code} or a link from `moosicbox-server sign-in-link`"
            );
        }
    }

    /// Starts pairing a new device called `name`.
    ///
    /// The request is approved at once when it gives the logged setup code or,
    /// while no device is signed in, comes from the server's own network. The
    /// first device becomes the server's owner. Otherwise it waits for a
    /// signed-in device to [`approve`](Self::approve) it.
    ///
    /// # Errors
    ///
    /// * [`PairingError::InvalidName`] if `name` is empty or longer than 64
    ///   characters
    /// * [`PairingError::WrongSetupCode`] if `setup_code` isn't the logged
    ///   one. After [`MAX_SETUP_CODE_ATTEMPTS`] wrong ones the server makes and
    ///   logs a new one.
    /// * [`PairingError::TooManyRequests`] if [`MAX_PENDING_PAIRINGS`]
    ///   requests are waiting, or [`MAX_PENDING_PAIRINGS_PER_ADDRESS`] from
    ///   this address, or if a setup code is given within
    ///   [`SETUP_CODE_LOCKOUT`] of too many wrong ones
    /// * [`PairingError::DeviceAuth`] if the operating system's random number
    ///   source fails
    pub fn start_pairing(
        &self,
        name: &str,
        setup_code: Option<&str>,
        origin: PairingOrigin,
    ) -> Result<DeviceAuthorizationResponse, PairingError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
            return Err(PairingError::InvalidName);
        }

        // It works with signed-in devices too, which may all be lost
        let has_setup_code = match setup_code.map(normalize_code) {
            Some(code) if !code.is_empty() => {
                if !self.check_setup_code(&code)? {
                    return Err(PairingError::WrongSetupCode);
                }
                true
            }
            _ => false,
        };

        let now = now();
        let device_code = random_hex(32).map_err(DeviceAuthError::from)?;

        let mut pairings = lock(&self.inner.pairings);
        pairings.retain(|_, pairing| pairing.expires > now);

        if pairings.len() >= MAX_PENDING_PAIRINGS
            || origin.address.is_some_and(|address| {
                pairings
                    .values()
                    .filter(|pairing| pairing.address == Some(address))
                    .count()
                    >= MAX_PENDING_PAIRINGS_PER_ADDRESS
            })
        {
            return Err(PairingError::TooManyRequests);
        }

        // Only one device can become the owner, even if two ask at once
        let owner_taken = self.inner.signing_in_owner.load(Ordering::SeqCst)
            || pairings.values().any(|pairing| {
                matches!(pairing.status, PairingStatus::Approved { owner: true, .. })
            });
        let owner = !self.has_devices() && !owner_taken;
        let is_approved = has_setup_code || (owner && origin.local_network);

        let user_code = loop {
            let code = random_code().map_err(DeviceAuthError::from)?;
            if !pairings.values().any(|pairing| pairing.user_code == code) {
                break code;
            }
        };

        pairings.insert(
            hash_token(&device_code),
            Pairing {
                user_code: user_code.clone(),
                name: name.to_string(),
                address: origin.address,
                expires: now + PAIRING_TTL,
                interval: POLL_INTERVAL_SECS,
                last_poll: None,
                status: if is_approved {
                    PairingStatus::Approved {
                        owner,
                        rights: DeviceRights::Full,
                    }
                } else {
                    PairingStatus::Pending
                },
            },
        );
        drop(pairings);

        if is_approved {
            let owner = if owner { " as this server's owner" } else { "" };
            log::info!("'{name}' is pairing{owner}");
        } else {
            log::info!(
                "'{name}' is waiting to pair with the code {}",
                format_code(&user_code)
            );
        }

        Ok(DeviceAuthorizationResponse {
            device_code,
            user_code: format_code(&user_code),
            expires_in: PAIRING_TTL.as_secs(),
            interval: POLL_INTERVAL_SECS,
        })
    }

    /// Checks a setup code. After too many wrong ones it makes a new one and
    /// stops taking any for a while.
    fn check_setup_code(&self, code: &str) -> Result<bool, PairingError> {
        let now = now();
        let mut setup = lock(&self.inner.setup_code);
        if setup.locked_until.is_some_and(|until| until > now) {
            return Err(PairingError::TooManyRequests);
        }

        if bool::from(code.as_bytes().ct_eq(setup.code.as_bytes())) {
            // It works once
            setup.code = random_code().map_err(DeviceAuthError::from)?;
            setup.failures = 0;
            drop(setup);
            self.log_setup_code();
            return Ok(true);
        }

        setup.failures += 1;
        if setup.failures >= MAX_SETUP_CODE_ATTEMPTS {
            setup.code = random_code().map_err(DeviceAuthError::from)?;
            setup.failures = 0;
            setup.locked_until = Some(now + SETUP_CODE_LOCKOUT);
            drop(setup);
            log::warn!(
                "Too many wrong setup codes, so there's a new one, which works in {} seconds",
                SETUP_CODE_LOCKOUT.as_secs()
            );
            self.log_setup_code();
        }
        Ok(false)
    }

    /// Answers a token request: a pairing's device code or a refresh token.
    ///
    /// # Errors
    ///
    /// * [`TokenError::Rejected`] with [`TokenErrorCode::UnsupportedGrantType`]
    ///   or [`TokenErrorCode::InvalidRequest`] for a malformed request, or the
    ///   reasons [`poll`](Self::poll) and [`refresh`](Self::refresh) give
    /// * [`TokenError::DeviceAuth`] if storage or signing fails
    pub async fn token(&self, request: &TokenRequest) -> Result<TokenResponse, TokenError> {
        match request.grant_type.as_str() {
            DEVICE_CODE_GRANT_TYPE => {
                let code = request
                    .device_code
                    .as_deref()
                    .ok_or(TokenErrorCode::InvalidRequest)?;
                self.poll(code).await
            }
            REFRESH_TOKEN_GRANT_TYPE => {
                let token = request
                    .refresh_token
                    .as_deref()
                    .ok_or(TokenErrorCode::InvalidRequest)?;
                self.refresh(token).await
            }
            _ => Err(TokenErrorCode::UnsupportedGrantType.into()),
        }
    }

    /// Asks for a pairing's tokens with its device code. Once it's approved
    /// this signs the device in and hands them out, once.
    ///
    /// # Errors
    ///
    /// * [`TokenError::Rejected`] with
    ///   * [`TokenErrorCode::AuthorizationPending`] until it's approved
    ///   * [`TokenErrorCode::SlowDown`] when asked again sooner than the
    ///     interval, which grows by 5 seconds
    ///   * [`TokenErrorCode::AccessDenied`] if it was turned down
    ///   * [`TokenErrorCode::ExpiredToken`] if it expired
    ///   * [`TokenErrorCode::InvalidGrant`] for an unknown device code
    /// * [`TokenError::DeviceAuth`] if storage or signing fails
    pub async fn poll(&self, device_code: &str) -> Result<TokenResponse, TokenError> {
        let hash = hash_token(device_code);
        let now = now();

        let (name, owner, rights) = self.take_approved_pairing(&hash, now)?;

        let device_id = self.create_device(&name, owner, rights).await;
        if owner {
            self.inner.signing_in_owner.store(false, Ordering::SeqCst);
        }
        let device_id = device_id?;
        log::info!("'{name}' paired");
        Ok(self.issue_tokens(&device_id).await?)
    }

    /// Takes an approved pairing out of the waiting ones, giving its device's
    /// name, whether it becomes the owner and its rights, or says why it can't
    /// yet.
    fn take_approved_pairing(
        &self,
        hash: &str,
        now: Duration,
    ) -> Result<(String, bool, DeviceRights), TokenErrorCode> {
        let mut pairings = lock(&self.inner.pairings);
        let pairing = pairings.get_mut(hash).ok_or(TokenErrorCode::InvalidGrant)?;

        let too_soon = pairing
            .last_poll
            .is_some_and(|last| now.saturating_sub(last) < Duration::from_secs(pairing.interval));
        pairing.last_poll = Some(now);

        let error = match pairing.status {
            _ if pairing.expires <= now => TokenErrorCode::ExpiredToken,
            PairingStatus::Denied => TokenErrorCode::AccessDenied,
            PairingStatus::Pending if too_soon => {
                pairing.interval += 5;
                return Err(TokenErrorCode::SlowDown);
            }
            PairingStatus::Pending => return Err(TokenErrorCode::AuthorizationPending),
            PairingStatus::Approved { owner, rights } => {
                let name = std::mem::take(&mut pairing.name);
                pairings.remove(hash);
                if owner {
                    self.inner.signing_in_owner.store(true, Ordering::SeqCst);
                }
                return Ok((name, owner, rights));
            }
        };

        // Expired and turned-down requests are only answered once
        pairings.remove(hash);
        drop(pairings);
        Err(error)
    }

    /// Approves the pairing request with `user_code`, signing its device in
    /// with `rights` the next time it asks.
    ///
    /// Returns `false` if no request with that code is waiting.
    #[must_use]
    pub fn approve(&self, user_code: &str, rights: DeviceRights) -> bool {
        self.decide(
            user_code,
            PairingStatus::Approved {
                owner: false,
                rights,
            },
        )
    }

    /// Turns down the pairing request with `user_code`.
    ///
    /// Returns `false` if no request with that code is waiting.
    #[must_use]
    pub fn deny(&self, user_code: &str) -> bool {
        self.decide(user_code, PairingStatus::Denied)
    }

    fn decide(&self, user_code: &str, status: PairingStatus) -> bool {
        let code = normalize_code(user_code);
        let now = now();
        let mut pairings = lock(&self.inner.pairings);
        let Some(pairing) = pairings.values_mut().find(|pairing| {
            pairing.status == PairingStatus::Pending
                && pairing.expires > now
                && bool::from(pairing.user_code.as_bytes().ct_eq(code.as_bytes()))
        }) else {
            return false;
        };
        pairing.status = status;
        let name = pairing.name.clone();
        drop(pairings);
        let decision = if status == PairingStatus::Denied {
            "turned down"
        } else {
            "approved"
        };
        log::info!("Pairing '{name}' was {decision}");
        true
    }

    /// Exchanges a refresh token for new tokens. The refresh token stops
    /// working.
    ///
    /// # Errors
    ///
    /// * [`TokenError::Rejected`] with [`TokenErrorCode::InvalidGrant`] if
    ///   the refresh token is unknown, expired, was already used or belongs
    ///   to a signed-out device. A refresh token used twice also signs its
    ///   device out, unless it's a device asking again within
    ///   [`REFRESH_REUSE_GRACE`] for the answer it lost (see the
    ///   [module docs](self)).
    /// * [`TokenError::DeviceAuth`] if storage or signing fails
    pub async fn refresh(&self, refresh_token: &str) -> Result<TokenResponse, TokenError> {
        let db = &self.inner.db;
        let hash = hash_token(refresh_token);
        let now = now().as_secs();

        let Some(row) = db
            .select("auth_refresh_tokens")
            .where_eq("token_hash", hash.as_str())
            .execute_first(&**db)
            .await?
        else {
            return Err(TokenErrorCode::InvalidGrant.into());
        };

        let device_id: String = (&row)
            .to_value("device_id")
            .map_err(DeviceAuthError::from)?;
        let used: Option<i64> = (&row).to_value("used").map_err(DeviceAuthError::from)?;
        let expires: i64 = (&row).to_value("expires").map_err(DeviceAuthError::from)?;

        if !self.is_active(&device_id) || expires <= to_i64(now) {
            return Err(TokenErrorCode::InvalidGrant.into());
        }
        if let Some(used) = used {
            if self.lost_last_refresh(&device_id, &hash, used, now).await? {
                log::info!("Device {device_id} asked again for the tokens of its last refresh");
                return Ok(self.issue_tokens(&device_id).await?);
            }
            self.signal_reuse(&device_id).await?;
            return Err(TokenErrorCode::InvalidGrant.into());
        }

        // Only one of two requests racing with the same token gets through
        let claimed = db
            .update("auth_refresh_tokens")
            .value("used", to_i64(now))
            .where_eq("token_hash", hash.as_str())
            .where_eq("used", DatabaseValue::Null)
            .execute(&**db)
            .await?;
        if claimed.is_empty() {
            self.signal_reuse(&device_id).await?;
            return Err(TokenErrorCode::InvalidGrant.into());
        }

        // Used tokens are kept until they'd have expired, to catch reuse
        db.delete("auth_refresh_tokens")
            .where_eq("device_id", device_id.as_str())
            .where_lte("expires", to_i64(now))
            .execute(&**db)
            .await?;

        Ok(self.issue_tokens(&device_id).await?)
    }

    /// Whether the refresh token with `hash`, which `device_id` used at
    /// `used`, is coming back because the answer to that refresh was lost:
    /// it's within [`REFRESH_REUSE_GRACE`] and no other refresh token was used
    /// since (or in the same second, to be safe). If so, the tokens that
    /// answer carried are marked used.
    async fn lost_last_refresh(
        &self,
        device_id: &str,
        hash: &str,
        used: i64,
        now: u64,
    ) -> Result<bool, DeviceAuthError> {
        if to_i64(now).saturating_sub(used) > to_i64(REFRESH_REUSE_GRACE.as_secs()) {
            return Ok(false);
        }

        let db = &self.inner.db;
        let refreshed_since = db
            .select("auth_refresh_tokens")
            .columns(&["token_hash"])
            .where_eq("device_id", device_id)
            .where_not_eq("token_hash", hash)
            .where_gte("used", used)
            .execute_first(&**db)
            .await?
            .is_some();
        if refreshed_since {
            return Ok(false);
        }

        db.update("auth_refresh_tokens")
            .value("used", to_i64(now))
            .where_eq("device_id", device_id)
            .where_eq("used", DatabaseValue::Null)
            .execute(&**db)
            .await?;
        Ok(true)
    }

    async fn signal_reuse(&self, device_id: &str) -> Result<(), DeviceAuthError> {
        log::warn!(
            "A refresh token for device {device_id} was used twice, which means it was copied, so \
             the device is signed out"
        );
        let _changing = self.inner.changing_devices.lock().await;
        // Even the last one with full rights: this is no mistake
        self.sign_out_device(device_id).await?;
        Ok(())
    }

    /// The database that sign-in is kept in.
    #[cfg(feature = "api")]
    pub(crate) fn db(&self) -> &ConfigDatabase {
        &self.inner.db
    }

    /// Signs in a new device called `name` with full rights, which the caller
    /// checked may do so. An empty name becomes "Magic link", and a long one is
    /// cut off.
    ///
    /// # Errors
    ///
    /// * If the device or its tokens can't be saved
    /// * If its access token can't be signed
    pub async fn sign_in(&self, name: &str) -> Result<TokenResponse, DeviceAuthError> {
        let name = match name.trim() {
            "" => "Magic link".to_string(),
            name => name.chars().take(MAX_NAME_LENGTH).collect(),
        };
        let device_id = self.create_device(&name, false, DeviceRights::Full).await?;
        log::info!("'{name}' signed in with a magic link");
        self.issue_tokens(&device_id).await
    }

    async fn create_device(
        &self,
        name: &str,
        owner: bool,
        rights: DeviceRights,
    ) -> Result<String, DeviceAuthError> {
        let db = &self.inner.db;
        let id = switchy_uuid::new_v4_string();
        let now = to_i64(now().as_secs());
        db.insert("auth_devices")
            .value("id", id.as_str())
            .value("name", name)
            .value("owner", i64::from(owner))
            .value("rights", rights.as_str())
            .value("created", now)
            .value("last_used", now)
            .execute(&**db)
            .await?;
        self.inner.active_devices.send_modify(|devices| {
            devices.insert(id.clone(), rights);
        });
        Ok(id)
    }

    /// Hands out a new access token and refresh token to a signed-in device.
    async fn issue_tokens(&self, device_id: &str) -> Result<TokenResponse, DeviceAuthError> {
        let db = &self.inner.db;
        let now = now().as_secs();
        let refresh_token = random_hex(32)?;

        db.insert("auth_refresh_tokens")
            .value("token_hash", hash_token(&refresh_token))
            .value("device_id", device_id)
            .value("created", to_i64(now))
            .value("expires", to_i64(now + REFRESH_TOKEN_TTL.as_secs()))
            .execute(&**db)
            .await?;
        db.update("auth_devices")
            .value("last_used", to_i64(now))
            .where_eq("id", device_id)
            .execute(&**db)
            .await?;

        Ok(TokenResponse {
            access_token: self.sign_access_token(device_id, now)?,
            token_type: "Bearer".to_string(),
            expires_in: ACCESS_TOKEN_TTL.as_secs(),
            refresh_token,
            device_id: device_id.to_string(),
        })
    }

    fn sign_access_token(&self, device_id: &str, now: u64) -> Result<String, DeviceAuthError> {
        let claims = AccessClaims {
            sub: device_id.to_string(),
            iat: now,
            exp: now + ACCESS_TOKEN_TTL.as_secs(),
        };
        self.sign(&claims, ACCESS_TOKEN_ASSERTION)
    }

    /// Signs `claims` for the use that `assertion` names.
    fn sign(&self, claims: &impl Serialize, assertion: &[u8]) -> Result<String, DeviceAuthError> {
        let payload = serde_json::to_vec(claims)?;
        let keys = read(&self.inner.keys);
        let footer = serde_json::to_vec(&AccessFooter {
            kid: keys.current.clone(),
        })?;
        let token = PublicToken::sign(
            &keys.keys[&keys.current].secret,
            &payload,
            Some(&footer),
            Some(assertion),
        );
        drop(keys);
        Ok(token?)
    }

    /// The claims of a token that this server signed for the use that
    /// `assertion` names.
    fn verify<T: serde::de::DeserializeOwned>(&self, token: &str, assertion: &[u8]) -> Option<T> {
        let token = UntrustedToken::<Public, V4>::try_from(token).ok()?;
        let footer = token.untrusted_footer();
        let kid = serde_json::from_slice::<AccessFooter>(footer).ok()?.kid;

        let keys = read(&self.inner.keys);
        let trusted = PublicToken::verify(
            &keys.keys.get(&kid)?.public,
            &token,
            Some(footer),
            Some(assertion),
        );
        drop(keys);
        serde_json::from_str(trusted.ok()?.payload()).ok()
    }

    /// `url`, the address of a file below `/files/` on this server, with a
    /// token that lets whoever has it read that file for [`MEDIA_URL_TTL`]. The
    /// token works for exactly this address, whatever host the server is
    /// reached at. While the server doesn't require sign-in, `url` stays as it
    /// is.
    ///
    /// Returns `None` if `url` is anything else.
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::Token`] or [`DeviceAuthError::Json`] if the token
    ///   can't be signed
    pub fn sign_media_url(&self, url: &str) -> Result<Option<String>, DeviceAuthError> {
        self.sign_media_url_until(url, now() + MEDIA_URL_TTL)
    }

    fn sign_media_url_until(
        &self,
        url: &str,
        expires: Duration,
    ) -> Result<Option<String>, DeviceAuthError> {
        let Ok(parsed) = url::Url::parse(url) else {
            return Ok(None);
        };
        if !parsed.path().starts_with(MEDIA_PATH_PREFIX) || parsed.fragment().is_some() {
            return Ok(None);
        }
        if !self.require_sign_in() {
            return Ok(Some(url.to_string()));
        }

        let query = parsed.query();
        let claims = MediaClaims {
            exp: expires.as_secs(),
        };
        let assertion = media_assertion(parsed.path(), query.unwrap_or_default())?;
        let token = self.sign(&claims, &assertion)?;
        let separator = if query.is_some() { '&' } else { '?' };
        Ok(Some(format!("{url}{separator}{MEDIA_TOKEN_PARAM}={token}")))
    }

    /// Whether `path` with `query` is an address that
    /// [`sign_media_url`](Self::sign_media_url) signed, and still works.
    #[must_use]
    pub fn is_signed_media_url(&self, path: &str, query: &str) -> bool {
        if !path.starts_with(MEDIA_PATH_PREFIX) {
            return false;
        }
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, _)| name == MEDIA_TOKEN_PARAM)
            .zip(media_assertion(path, query).ok())
            .and_then(|((_, token), assertion)| self.verify::<MediaClaims>(&token, &assertion))
            .is_some_and(|claims| claims.exp > now().as_secs())
    }

    /// The signed-in device an access token belongs to, if it's a valid,
    /// unexpired token for a device that's still signed in.
    #[must_use]
    pub fn verify_access_token(&self, token: &str) -> Option<String> {
        let claims = self.verify::<AccessClaims>(token, ACCESS_TOKEN_ASSERTION)?;

        let now = now().as_secs();
        // A minute's leeway for a token signed just before the clock stepped
        if claims.exp <= now || claims.iat > now + 60 {
            return None;
        }
        self.is_active(&claims.sub).then_some(claims.sub)
    }

    /// Works out who a request is from and what they may do by their own
    /// rights, given its bearer token and the value of its
    /// [`crate::INTERNAL_AUTH_HEADER`] header. Returns `None` when neither is
    /// one the server takes.
    ///
    /// The bearer token can be a device's access token, the static token, or
    /// the server's access token for the tunnel.
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::DatabaseFetch`] if the tunnel's tokens can't be
    ///   read
    pub async fn authenticate(
        &self,
        token: Option<&str>,
        internal: Option<&str>,
    ) -> Result<Option<Grant>, DeviceAuthError> {
        if internal.is_some_and(crate::is_internal_auth_secret) {
            return Ok(self.grant(Principal::Internal));
        }

        let Some(token) = token.filter(|token| !token.is_empty()) else {
            return Ok(None);
        };

        if token.starts_with(PublicToken::HEADER) {
            return Ok(self
                .verify_access_token(token)
                .and_then(|id| self.grant(Principal::Device(id))));
        }

        if let Some(expected) = &self.inner.static_token
            && bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
        {
            return Ok(self.grant(Principal::StaticToken));
        }

        let shared = crate::db::get_client_access_tokens(&self.inner.db).await?;
        Ok(shared
            .iter()
            .find(|shared| bool::from(token.as_bytes().ct_eq(shared.token.as_bytes())))
            .and_then(|shared| self.grant(Principal::SharedToken(shared_token_id(&shared.token)))))
    }

    fn grant(&self, principal: Principal) -> Option<Grant> {
        let rights = self.own_rights(&principal)?;
        Some(Grant { principal, rights })
    }

    /// Calls `action` with each of the server's access tokens for the tunnel
    /// that is revoked from now on, so the tunnel can stop using it. Only the
    /// first `action` counts.
    pub fn on_shared_token_revoked(&self, action: impl Fn(&str) + Send + Sync + 'static) {
        if self
            .inner
            .on_shared_token_revoked
            .set(Box::new(action))
            .is_err()
        {
            log::warn!("Revoked access tokens are already handled");
        }
    }

    /// The signed-in devices and the ones waiting to be approved.
    /// `current_device` is marked as the one asking. The server's access
    /// tokens for the tunnel are listed too, each as one device.
    ///
    /// # Errors
    ///
    /// * [`DeviceAuthError::Database`] or [`DeviceAuthError::Parse`] if the
    ///   devices can't be read
    pub async fn devices(&self, current_device: Option<&str>) -> Result<Devices, DeviceAuthError> {
        let db = &self.inner.db;
        let rows = db
            .select("auth_devices")
            .where_eq("revoked", DatabaseValue::Null)
            .execute(&**db)
            .await?;

        let expired = read(&self.inner.expired_devices).clone();
        let mut devices = rows
            .iter()
            .map(|row| {
                let id: String = row.to_value("id")?;
                Ok(Device {
                    expired: expired.contains(&id),
                    current: current_device == Some(id.as_str()),
                    id,
                    name: row.to_value("name")?,
                    owner: row.to_value("owner")?,
                    created: row.to_value("created")?,
                    last_used: row.to_value("last_used")?,
                    shared: false,
                    rights: crate::db::rights(row)?,
                })
            })
            .collect::<Result<Vec<_>, ParseError>>()?;
        let shared = crate::db::get_client_access_tokens(db).await?;
        devices.extend(shared.iter().map(|shared| {
            let id = shared_token_id(&shared.token);
            let created = u64::try_from(shared.created.and_utc().timestamp()).unwrap_or(0);
            Device {
                current: current_device == Some(id.as_str()),
                id,
                name: shared.host.as_deref().map_or_else(
                    || "Magic links".to_string(),
                    |host| {
                        let host = host.split_once("://").map_or(host, |(_, host)| host);
                        format!("Magic links through {host}")
                    },
                ),
                owner: false,
                created,
                last_used: created,
                shared: true,
                expired: false,
                rights: shared.rights,
            }
        }));
        devices.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));

        let now = now();
        let mut pending = lock(&self.inner.pairings)
            .values()
            .filter(|pairing| pairing.status == PairingStatus::Pending && pairing.expires > now)
            .map(|pairing| PendingDevice {
                user_code: format_code(&pairing.user_code),
                name: pairing.name.clone(),
                expires_in: pairing.expires.saturating_sub(now).as_secs(),
            })
            .collect::<Vec<_>>();
        pending.sort_by_key(|pending| std::cmp::Reverse(pending.expires_in));

        Ok(Devices {
            devices,
            pending,
            require_sign_in: self.require_sign_in(),
        })
    }

    /// Whether `device_id` is the last device with full rights, and has to
    /// stay. While the server doesn't require sign-in, that's only for the sake
    /// of other devices.
    fn is_last_full_device(&self, device_id: &str) -> bool {
        let devices = self.inner.active_devices.borrow();
        devices.get(device_id) == Some(&DeviceRights::Full)
            && !devices
                .iter()
                .any(|(id, rights)| id != device_id && *rights == DeviceRights::Full)
            && (self.require_sign_in() || devices.len() > 1)
    }

    /// Changes what a device may do, or whoever has one of the server's access
    /// tokens for the tunnel. That counts at once.
    ///
    /// Returns `false` if it isn't signed in.
    ///
    /// # Errors
    ///
    /// * [`DeviceChangeError::LastFullDevice`] if it would leave no device with
    ///   full rights
    /// * [`DeviceChangeError::DeviceAuth`] if the device can't be updated
    pub async fn set_device_rights(
        &self,
        device_id: &str,
        rights: DeviceRights,
    ) -> Result<bool, DeviceChangeError> {
        let _changing = self.inner.changing_devices.lock().await;
        let db = &self.inner.db;

        if device_id.starts_with(SHARED_TOKEN_ID_PREFIX) {
            let Some(shared) = self.shared_token(device_id).await? else {
                return Ok(false);
            };
            crate::db::set_client_access_token_rights(db, &shared.token, rights)
                .await
                .map_err(DeviceAuthError::from)?;
            let before = self.rights_of_shared_token(device_id);
            write(&self.inner.shared_token_rights).insert(device_id.to_string(), rights);
            self.lost_rights(before, rights).await?;
        } else {
            if !self.is_active(device_id) {
                return Ok(false);
            }
            if rights != DeviceRights::Full && self.is_last_full_device(device_id) {
                return Err(DeviceChangeError::LastFullDevice);
            }
            db.update("auth_devices")
                .value("rights", rights.as_str())
                .where_eq("id", device_id)
                .execute(&**db)
                .await
                .map_err(DeviceAuthError::from)?;
            // A refresh token used twice may have signed it out meanwhile
            let mut before = None;
            self.inner.active_devices.send_if_modified(|devices| {
                before = devices
                    .get_mut(device_id)
                    .map(|current| std::mem::replace(current, rights));
                before.is_some_and(|before| before != rights)
            });
            if let Some(before) = before {
                self.lost_rights(before, rights).await?;
            }
        }
        log::info!("Device {device_id} now has the rights {}", rights.as_str());
        Ok(true)
    }

    /// Deletes the magic tokens nobody used if someone had full rights
    /// `before`, but has fewer `now`: they could sign in again with one of
    /// theirs, which gives full rights.
    async fn lost_rights(
        &self,
        before: DeviceRights,
        now: DeviceRights,
    ) -> Result<(), DeviceAuthError> {
        if before == DeviceRights::Full && now != before {
            crate::db::delete_magic_tokens(&self.inner.db).await?;
        }
        Ok(())
    }

    /// Signs a device out: its access token stops working at once, and its
    /// refresh tokens are deleted. Its row stays, marked as signed out.
    ///
    /// Revoking one of the server's access tokens for the tunnel deletes it.
    ///
    /// Returns `false` if it wasn't signed in.
    ///
    /// # Errors
    ///
    /// * [`DeviceChangeError::LastFullDevice`] if it would leave no device with
    ///   full rights
    /// * [`DeviceChangeError::DeviceAuth`] if the device can't be updated
    pub async fn revoke_device(&self, device_id: &str) -> Result<bool, DeviceChangeError> {
        let _changing = self.inner.changing_devices.lock().await;
        if device_id.starts_with(SHARED_TOKEN_ID_PREFIX) {
            return Ok(self.revoke_shared_token(device_id).await?);
        }
        if self.is_last_full_device(device_id) {
            return Err(DeviceChangeError::LastFullDevice);
        }
        Ok(self.sign_out_device(device_id).await?)
    }

    /// Signs a device out, which takes holding `changing_devices`.
    async fn sign_out_device(&self, device_id: &str) -> Result<bool, DeviceAuthError> {
        let db = &self.inner.db;
        let revoked = db
            .update("auth_devices")
            .value("revoked", to_i64(now().as_secs()))
            .where_eq("id", device_id)
            .where_eq("revoked", DatabaseValue::Null)
            .execute(&**db)
            .await?;
        db.delete("auth_refresh_tokens")
            .where_eq("device_id", device_id)
            .execute(&**db)
            .await?;
        let mut before = None;
        self.inner.active_devices.send_if_modified(|devices| {
            before = devices.remove(device_id);
            before.is_some()
        });
        let was_active = before.is_some();
        write(&self.inner.expired_devices).remove(device_id);

        if let Some(before) = before {
            log::info!("Device {device_id} was signed out");
            self.log_setup_code();
            self.lost_rights(before, DeviceRights::ListenOnly).await?;
        }
        Ok(was_active || !revoked.is_empty())
    }

    /// The server's access token for the tunnel that has `id` in the list of
    /// devices.
    async fn shared_token(
        &self,
        id: &str,
    ) -> Result<Option<crate::db::ClientAccessToken>, DeviceAuthError> {
        Ok(crate::db::get_client_access_tokens(&self.inner.db)
            .await?
            .into_iter()
            .find(|shared| shared_token_id(&shared.token) == id))
    }

    async fn revoke_shared_token(&self, id: &str) -> Result<bool, DeviceAuthError> {
        let db = &self.inner.db;
        let Some(shared) = self.shared_token(id).await? else {
            return Ok(false);
        };

        crate::db::delete_client_access_token(db, &shared.token).await?;
        write(&self.inner.revoked_shared_tokens).insert(id.to_string());
        log::info!("The access token that magic links handed out was revoked");
        if let Some(action) = self.inner.on_shared_token_revoked.get() {
            action(&shared.token);
        }
        self.lost_rights(shared.rights, DeviceRights::ListenOnly)
            .await?;
        Ok(true)
    }
}

/// What the ID of one of the server's access tokens for the tunnel starts
/// with in the list of devices. The IDs of devices are UUIDs.
const SHARED_TOKEN_ID_PREFIX: &str = "shared-";

/// The ID in the list of devices of one of the server's access tokens for the
/// tunnel, which doesn't give the token away.
fn shared_token_id(token: &str) -> String {
    format!("{SHARED_TOKEN_ID_PREFIX}{}", hash_token(token))
}

/// What a media token is signed for: the address without the token itself.
/// Its parameters count decoded and in any order, since a renderer may write
/// the same address differently.
fn media_assertion(path: &str, query: &str) -> Result<Vec<u8>, serde_json::Error> {
    let mut params = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(name, _)| name != MEDIA_TOKEN_PARAM)
        .collect::<Vec<_>>();
    params.sort();
    let mut assertion = MEDIA_TOKEN_ASSERTION.to_vec();
    serde_json::to_writer(&mut assertion, &(path, params))?;
    Ok(assertion)
}

async fn load_signing_keys(db: &ConfigDatabase) -> Result<SigningKeys, DeviceAuthError> {
    let rows = db.select("auth_signing_keys").execute(&**db).await?;

    let mut keys = BTreeMap::new();
    let mut newest: Option<(i64, String)> = None;
    for row in &rows {
        let id: String = row.to_value("id")?;
        let created: i64 = row.to_value("created")?;
        let secret: String = row.to_value("secret_key")?;
        let secret = hex::decode(secret).map_err(|e| DeviceAuthError::Token(e.to_string()))?;
        let secret = AsymmetricSecretKey::<V4>::from(&secret)?;
        let public = AsymmetricPublicKey::<V4>::try_from(&secret)?;
        if newest.as_ref().is_none_or(|(newest, _)| created > *newest) {
            newest = Some((created, id.clone()));
        }
        keys.insert(id, SigningKey { secret, public });
    }

    if let Some((_, current)) = newest {
        return Ok(SigningKeys { current, keys });
    }

    let pair = AsymmetricKeyPair::<V4>::generate()?;
    let id = random_hex(8)?;
    db.insert("auth_signing_keys")
        .value("id", id.as_str())
        .value("secret_key", hex::encode(pair.secret.as_bytes()))
        .value("created", to_i64(now().as_secs()))
        .execute(&**db)
        .await?;
    keys.insert(
        id.clone(),
        SigningKey {
            secret: pair.secret,
            public: pair.public,
        },
    );
    Ok(SigningKeys { current: id, keys })
}

/// Whether sign-in was chosen to be required, if either was chosen.
async fn load_require_sign_in(db: &ConfigDatabase) -> Result<Option<bool>, DeviceAuthError> {
    Ok(db
        .select("auth_settings")
        .execute_first(&**db)
        .await?
        .map(|row| row.to_value::<bool>("require_sign_in"))
        .transpose()?)
}

/// The devices that weren't signed out: the ones whose sign-in is good, with what each may do, and
/// the ones whose sign-in expired.
async fn load_devices(
    db: &ConfigDatabase,
) -> Result<(BTreeMap<String, DeviceRights>, BTreeSet<String>), DeviceAuthError> {
    let expired = to_i64(now().saturating_sub(REFRESH_TOKEN_TTL).as_secs());
    let mut devices = (BTreeMap::new(), BTreeSet::new());
    for row in &db
        .select("auth_devices")
        .where_eq("revoked", DatabaseValue::Null)
        .execute(&**db)
        .await?
    {
        let id: String = row.to_value("id")?;
        let last_used: i64 = row.to_value("last_used")?;
        if last_used > expired {
            devices.0.insert(id, crate::db::rights(row)?);
        } else {
            devices.1.insert(id);
        }
    }
    Ok(devices)
}

/// SHA-256 of a token, in hex. Tokens are 256 random bits, so a fast hash is
/// enough: there's nothing to guess.
fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn random_bytes<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut bytes = [0; N];
    switchy_random::os_fill_bytes(&mut bytes)?;
    Ok(bytes)
}

fn random_hex(len: usize) -> std::io::Result<String> {
    let mut bytes = vec![0; len];
    switchy_random::os_fill_bytes(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// A random code of [`CODE_LENGTH`] letters from [`CODE_ALPHABET`].
fn random_code() -> std::io::Result<String> {
    // 256 % 20 isn't 0, so bytes past the last whole multiple of 20 are
    // skipped rather than biasing the first letters
    const LIMIT: u8 = u8::MAX - (u8::MAX % 20) - 1;
    let mut code = String::with_capacity(CODE_LENGTH);
    while code.len() < CODE_LENGTH {
        for byte in random_bytes::<16>()? {
            if byte <= LIMIT && code.len() < CODE_LENGTH {
                code.push(char::from(
                    CODE_ALPHABET[usize::from(byte) % CODE_ALPHABET.len()],
                ));
            }
        }
    }
    Ok(code)
}

/// A code as people type it: upper case, without dashes or spaces.
fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// A code as it's shown: `BCDF-GHJK`.
fn format_code(code: &str) -> String {
    let (first, second) = code.split_at(code.len() / 2);
    format!("{first}-{second}")
}

fn now() -> Duration {
    switchy_time::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use moosicbox_schema::get_sqlite_config_migrations;
    use pretty_assertions::assert_eq;
    use switchy_schema_test_utils::MigrationTestBuilder;

    use super::*;
    use switchy_async::time::timeout;

    const LAN: PairingOrigin = PairingOrigin {
        address: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))),
        local_network: true,
    };

    const REMOTE: PairingOrigin = PairingOrigin {
        address: Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7))),
        local_network: false,
    };

    async fn config_db() -> ConfigDatabase {
        let db = ConfigDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_config_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .run(&*db)
            .await
            .unwrap();
        db
    }

    async fn auth() -> DeviceAuth {
        DeviceAuth::init(config_db().await, None, false)
            .await
            .unwrap()
    }

    fn rejected(result: Result<TokenResponse, TokenError>) -> TokenErrorCode {
        match result {
            Err(TokenError::Rejected(code)) => code,
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    /// Lets the next poll through without waiting out the interval.
    fn forget_last_poll(auth: &DeviceAuth) {
        for pairing in lock(&auth.inner.pairings).values_mut() {
            pairing.last_poll = None;
        }
    }

    /// Pairs the first device from the server's network.
    async fn owner(auth: &DeviceAuth) -> TokenResponse {
        let pairing = auth.start_pairing("Owner's laptop", None, LAN).unwrap();
        auth.poll(&pairing.device_code).await.unwrap()
    }

    /// Pairs another device, approved by code.
    async fn paired(auth: &DeviceAuth, name: &str) -> TokenResponse {
        let pairing = auth.start_pairing(name, None, LAN).unwrap();
        assert!(auth.approve(&pairing.user_code, DeviceRights::Full));
        auth.poll(&pairing.device_code).await.unwrap()
    }

    #[test_log::test(switchy_async::test)]
    async fn the_first_device_on_the_network_becomes_the_owner() {
        let auth = auth().await;
        assert!(!auth.has_devices());

        let tokens = owner(&auth).await;

        assert_eq!(tokens.token_type, "Bearer");
        assert!(tokens.access_token.starts_with("v4.public."));
        assert_eq!(
            auth.verify_access_token(&tokens.access_token),
            Some(tokens.device_id.clone())
        );

        let devices = auth.devices(Some(&tokens.device_id)).await.unwrap();
        assert_eq!(devices.devices.len(), 1);
        let device = &devices.devices[0];
        assert_eq!(device.name, "Owner's laptop");
        assert!(device.owner);
        assert!(device.current);
        assert_eq!(devices.pending, vec![]);
    }

    #[test_log::test(switchy_async::test)]
    async fn only_one_device_becomes_the_owner() {
        let auth = auth().await;

        let first = auth.start_pairing("First", None, LAN).unwrap();
        let second = auth.start_pairing("Second", None, LAN).unwrap();

        auth.poll(&first.device_code).await.unwrap();
        assert_eq!(
            rejected(auth.poll(&second.device_code).await),
            TokenErrorCode::AuthorizationPending
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn no_one_else_becomes_the_owner_while_the_owner_signs_in() {
        let auth = auth().await;
        let first = auth.start_pairing("First", None, LAN).unwrap();

        // The owner's pairing has left the waiting ones, but its device isn't
        // saved yet
        assert_eq!(
            auth.take_approved_pairing(&hash_token(&first.device_code), now()),
            Ok(("First".to_string(), true, DeviceRights::Full))
        );
        let second = auth.start_pairing("Second", None, LAN).unwrap();
        assert_eq!(
            rejected(auth.poll(&second.device_code).await),
            TokenErrorCode::AuthorizationPending
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_device_from_outside_the_network_waits_for_approval() {
        let auth = auth().await;
        let pairing = auth.start_pairing("Phone", None, REMOTE).unwrap();
        assert_eq!(pairing.user_code.len(), 9);
        assert_eq!(&pairing.user_code[4..5], "-");

        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::AuthorizationPending
        );

        let pending = auth.devices(None).await.unwrap().pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].name, "Phone");
        assert_eq!(pending[0].user_code, pairing.user_code);

        // People can type the code in lower case, without the dash
        let typed = pairing.user_code.replace('-', "").to_lowercase();
        assert!(auth.approve(&typed, DeviceRights::Full));
        assert!(
            !auth.approve(&typed, DeviceRights::Full),
            "a code can only be approved once"
        );

        forget_last_poll(&auth);
        let tokens = auth.poll(&pairing.device_code).await.unwrap();
        assert!(auth.verify_access_token(&tokens.access_token).is_some());

        let devices = auth.devices(None).await.unwrap();
        assert_eq!(devices.pending, vec![]);
        assert!(!devices.devices[0].owner);

        // Tokens are handed out once
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::InvalidGrant
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn later_devices_need_approval_even_on_the_network() {
        let auth = auth().await;
        owner(&auth).await;

        let pairing = auth.start_pairing("Kitchen tablet", None, LAN).unwrap();
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::AuthorizationPending
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn the_setup_code_signs_in_the_first_device_from_anywhere_once() {
        let auth = auth().await;
        let code = format_code(&lock(&auth.inner.setup_code).code);

        let pairing = auth.start_pairing("Phone", Some(&code), REMOTE).unwrap();
        let tokens = auth.poll(&pairing.device_code).await.unwrap();
        assert!(auth.devices(None).await.unwrap().devices[0].owner);
        assert!(auth.verify_access_token(&tokens.access_token).is_some());

        assert!(matches!(
            auth.start_pairing("Other phone", Some(&code), REMOTE),
            Err(PairingError::WrongSetupCode)
        ));
    }

    #[test_log::test(switchy_async::test)]
    async fn the_setup_code_signs_in_when_the_only_device_lost_its_sign_in() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        auth.set_require_sign_in(true).await.unwrap();
        owner(&auth).await;
        // As after 90 days without use. The server can't know when an app
        // forgot its tokens, so it still counts as signed in
        db.delete("auth_refresh_tokens")
            .execute(&*db)
            .await
            .unwrap();

        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        assert!(auth.has_devices());
        let code = lock(&auth.inner.setup_code).code.clone();
        let pairing = auth.start_pairing("Phone", Some(&code), REMOTE).unwrap();
        let tokens = auth.poll(&pairing.device_code).await.unwrap();

        assert!(auth.verify_access_token(&tokens.access_token).is_some());
        let devices = auth.devices(None).await.unwrap().devices;
        let owners = devices.iter().filter(|device| device.owner).count();
        assert_eq!((devices.len(), owners), (2, 1));
    }

    #[test_log::test(switchy_async::test)]
    async fn wrong_setup_codes_are_turned_down_and_the_code_changes_after_too_many() {
        let auth = auth().await;
        let code = lock(&auth.inner.setup_code).code.clone();

        for _ in 0..MAX_SETUP_CODE_ATTEMPTS {
            assert!(matches!(
                auth.start_pairing("Phone", Some("XXXX-XXXX"), REMOTE),
                Err(PairingError::WrongSetupCode)
            ));
        }

        assert_ne!(lock(&auth.inner.setup_code).code, code);

        // Even the new code isn't taken for a while
        let new_code = lock(&auth.inner.setup_code).code.clone();
        assert!(matches!(
            auth.start_pairing("Phone", Some(&new_code), REMOTE),
            Err(PairingError::TooManyRequests)
        ));

        lock(&auth.inner.setup_code).locked_until = Some(now());
        assert!(matches!(
            auth.start_pairing("Phone", Some(&code), REMOTE),
            Err(PairingError::WrongSetupCode)
        ));
        let pairing = auth
            .start_pairing("Phone", Some(&new_code), REMOTE)
            .unwrap();
        auth.poll(&pairing.device_code).await.unwrap();
        assert!(auth.has_devices());
    }

    #[test_log::test(switchy_async::test)]
    async fn asking_too_often_slows_the_device_down() {
        let auth = auth().await;
        let pairing = auth.start_pairing("Phone", None, REMOTE).unwrap();

        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::AuthorizationPending
        );
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::SlowDown
        );
        let interval = lock(&auth.inner.pairings).values().next().unwrap().interval;
        assert_eq!(interval, POLL_INTERVAL_SECS + 5);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_turned_down_device_is_told_once() {
        let auth = auth().await;
        let pairing = auth.start_pairing("Stranger", None, REMOTE).unwrap();

        assert!(auth.deny(&pairing.user_code));
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::AccessDenied
        );
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::InvalidGrant
        );
        assert!(!auth.has_devices());
    }

    #[test_log::test(switchy_async::test)]
    async fn an_expired_pairing_request_cant_be_approved_or_used() {
        let auth = auth().await;
        let pairing = auth.start_pairing("Phone", None, REMOTE).unwrap();

        for pairing in lock(&auth.inner.pairings).values_mut() {
            pairing.expires = now().saturating_sub(Duration::from_secs(1));
        }

        assert!(!auth.approve(&pairing.user_code, DeviceRights::Full));
        assert_eq!(auth.devices(None).await.unwrap().pending, vec![]);
        assert_eq!(
            rejected(auth.poll(&pairing.device_code).await),
            TokenErrorCode::ExpiredToken
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn pairing_requests_are_limited() {
        let auth = auth().await;

        for i in 0..MAX_PENDING_PAIRINGS_PER_ADDRESS {
            auth.start_pairing(&format!("Device {i}"), None, REMOTE)
                .unwrap();
        }
        assert!(matches!(
            auth.start_pairing("One more", None, REMOTE),
            Err(PairingError::TooManyRequests)
        ));

        for i in MAX_PENDING_PAIRINGS_PER_ADDRESS..MAX_PENDING_PAIRINGS {
            let origin = PairingOrigin {
                address: Some(IpAddr::V4(Ipv4Addr::new(
                    198,
                    51,
                    100,
                    u8::try_from(i).unwrap(),
                ))),
                local_network: false,
            };
            auth.start_pairing(&format!("Device {i}"), None, origin)
                .unwrap();
        }
        let elsewhere = PairingOrigin {
            address: Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 250))),
            local_network: false,
        };
        assert!(matches!(
            auth.start_pairing("One more", None, elsewhere),
            Err(PairingError::TooManyRequests)
        ));
    }

    #[test_log::test(switchy_async::test)]
    async fn names_must_be_given_and_short() {
        let auth = auth().await;
        assert!(matches!(
            auth.start_pairing("  ", None, LAN),
            Err(PairingError::InvalidName)
        ));
        assert!(matches!(
            auth.start_pairing(&"x".repeat(65), None, LAN),
            Err(PairingError::InvalidName)
        ));
    }

    #[test_log::test(switchy_async::test)]
    async fn refreshing_replaces_both_tokens() {
        let auth = auth().await;
        let tokens = owner(&auth).await;

        let refreshed = auth.refresh(&tokens.refresh_token).await.unwrap();

        assert_ne!(refreshed.refresh_token, tokens.refresh_token);
        assert_eq!(refreshed.device_id, tokens.device_id);
        assert_eq!(
            auth.verify_access_token(&refreshed.access_token),
            Some(tokens.device_id.clone())
        );

        let again = auth.refresh(&refreshed.refresh_token).await.unwrap();
        assert!(auth.verify_access_token(&again.access_token).is_some());
    }

    #[test_log::test(switchy_async::test)]
    async fn a_refresh_token_used_twice_signs_the_device_out() {
        let auth = auth().await;
        let owner = owner(&auth).await;
        let tokens = paired(&auth, "Phone").await;

        let refreshed = auth.refresh(&tokens.refresh_token).await.unwrap();
        used_ago(&auth, &tokens.refresh_token, REFRESH_REUSE_GRACE).await;

        // Someone with a copy of the old refresh token tries it
        assert_eq!(
            rejected(auth.refresh(&tokens.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );

        // The device is signed out, so its newer tokens stop working too
        assert_eq!(auth.verify_access_token(&refreshed.access_token), None);
        assert_eq!(
            rejected(auth.refresh(&refreshed.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );

        // Other devices aren't affected
        assert!(auth.verify_access_token(&owner.access_token).is_some());
        let devices = auth.devices(None).await.unwrap().devices;
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, owner.device_id);
    }

    /// Makes `refresh_token` look used `ago`, plus a second.
    async fn used_ago(auth: &DeviceAuth, refresh_token: &str, ago: Duration) {
        let db = &auth.inner.db;
        db.update("auth_refresh_tokens")
            .value("used", to_i64(now().as_secs() - ago.as_secs() - 1))
            .where_eq("token_hash", hash_token(refresh_token))
            .execute(&**db)
            .await
            .unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn a_device_that_lost_the_answer_to_a_refresh_can_ask_again() {
        let auth = auth().await;
        let tokens = owner(&auth).await;

        // The answer never arrives
        let lost = auth.refresh(&tokens.refresh_token).await.unwrap();

        let retried = auth.refresh(&tokens.refresh_token).await.unwrap();
        assert!(auth.verify_access_token(&retried.access_token).is_some());
        let refreshed = auth.refresh(&retried.refresh_token).await.unwrap();

        // Once refreshed since, the old token is a copy again, and so are the
        // lost tokens if they turn up
        assert_eq!(
            rejected(auth.refresh(&lost.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );
        assert_eq!(auth.verify_access_token(&refreshed.access_token), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn the_lost_answer_to_a_refresh_signs_the_device_out_if_it_turns_up_later() {
        let auth = auth().await;
        let tokens = owner(&auth).await;

        let lost = auth.refresh(&tokens.refresh_token).await.unwrap();
        auth.refresh(&tokens.refresh_token).await.unwrap();

        // The lost answer was real, and whoever asked again had a copy
        used_ago(&auth, &lost.refresh_token, REFRESH_REUSE_GRACE).await;
        assert_eq!(
            rejected(auth.refresh(&lost.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );
        assert!(!auth.has_devices());
    }

    #[test_log::test(switchy_async::test)]
    async fn connections_stay_open_only_while_who_opened_them_is_let_in() {
        let db = config_db().await;
        db.insert("client_access_tokens")
            .value("token", "shared")
            .value("client_id", "client")
            .execute(&*db)
            .await
            .unwrap();
        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        let tokens = owner(&auth).await;
        // Another one stays with full rights
        paired(&auth, "Laptop").await;
        let grant = |principal| Grant {
            principal,
            rights: DeviceRights::Full,
        };
        let device = grant(Principal::Device(tokens.device_id.clone()));
        let shared = grant(Principal::SharedToken(shared_token_id("shared")));
        let anonymous = grant(Principal::Anonymous);

        auth.set_require_sign_in(false).await.unwrap();
        for grant in [&device, &shared, &anonymous] {
            assert!(auth.still_allows(grant), "{grant:?}");
        }
        auth.set_require_sign_in(true).await.unwrap();
        assert!(!auth.still_allows(&anonymous));
        for grant in [&device, &shared] {
            assert!(auth.still_allows(grant), "{grant:?}");

            let id = grant.principal.device_id().unwrap();
            assert!(
                auth.set_device_rights(id, DeviceRights::Player)
                    .await
                    .unwrap()
            );
            assert!(!auth.still_allows(grant), "{grant:?}");
            let player = Grant {
                rights: DeviceRights::Player,
                ..grant.clone()
            };
            assert!(auth.still_allows(&player), "{player:?}");
            // It could do as much without signing in
            auth.set_require_sign_in(false).await.unwrap();
            assert!(auth.still_allows(grant), "{grant:?}");
            auth.set_require_sign_in(true).await.unwrap();

            assert!(auth.revoke_device(id).await.unwrap());
            assert!(!auth.still_allows(&player), "{player:?}");
        }
        assert!(auth.still_allows(&grant(Principal::Internal)));
    }

    #[test_log::test(switchy_async::test)]
    async fn an_access_token_grants_what_its_device_may() {
        let auth = auth().await;
        owner(&auth).await;
        let pairing = auth.start_pairing("Display", None, LAN).unwrap();
        assert!(auth.approve(&pairing.user_code, DeviceRights::ListenOnly));
        let tokens = auth.poll(&pairing.device_code).await.unwrap();

        let grant = auth
            .authenticate(Some(&tokens.access_token), None)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(grant.principal, Principal::Device(tokens.device_id));
        assert_eq!(grant.rights, DeviceRights::ListenOnly);
    }

    #[test_log::test(switchy_async::test)]
    async fn rights_are_kept_across_restarts() {
        let db = config_db().await;
        db.insert("client_access_tokens")
            .value("token", "shared")
            .value("client_id", "client")
            .execute(&*db)
            .await
            .unwrap();
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        owner(&auth).await;
        let phone = paired(&auth, "Phone").await.device_id;
        let shared = shared_token_id("shared");
        for id in [&phone, &shared] {
            assert!(
                auth.set_device_rights(id, DeviceRights::ListenOnly)
                    .await
                    .unwrap()
            );
        }
        assert!(
            !auth
                .set_device_rights("nobody", DeviceRights::Player)
                .await
                .unwrap()
        );

        let auth = DeviceAuth::init(db, None, false).await.unwrap();

        assert_eq!(auth.shared_token_rights("shared"), DeviceRights::ListenOnly);
        let mut devices = auth.devices(None).await.unwrap().devices;
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            devices
                .iter()
                .map(|x| (x.name.as_str(), x.rights))
                .collect::<Vec<_>>(),
            [
                ("Magic links", DeviceRights::ListenOnly),
                ("Owner's laptop", DeviceRights::Full),
                ("Phone", DeviceRights::ListenOnly),
            ]
        );
        let grant = Grant {
            principal: Principal::Device(phone),
            rights: DeviceRights::ListenOnly,
        };
        assert!(auth.still_allows(&grant));
    }

    #[test_log::test(switchy_async::test)]
    async fn who_loses_full_rights_keeps_no_magic_token() {
        let auth = auth().await;
        owner(&auth).await;
        let laptop = paired(&auth, "Laptop").await.device_id;
        let tablet = paired(&auth, "Tablet").await.device_id;
        let set = async |id: &str, rights| {
            assert!(auth.set_device_rights(id, rights).await.unwrap());
        };
        let link = async || crate::create_magic_token(auth.db(), None).await.unwrap();
        let works =
            async |token: &str| crate::db::take_magic_token(auth.db(), token).await.unwrap();

        let token = link().await;
        set(&laptop, DeviceRights::Full).await;
        assert!(works(&token).await);

        let token = link().await;
        set(&laptop, DeviceRights::Player).await;
        assert!(!works(&token).await);

        // It couldn't make one anymore
        let token = link().await;
        set(&laptop, DeviceRights::ListenOnly).await;
        assert!(auth.revoke_device(&laptop).await.unwrap());
        assert!(works(&token).await);

        let token = link().await;
        assert!(auth.revoke_device(&tablet).await.unwrap());
        assert!(!works(&token).await);
    }

    #[test_log::test(switchy_async::test)]
    async fn the_last_device_with_full_rights_stays() {
        let auth = auth().await;
        let first = owner(&auth).await.device_id;
        let last = |result| matches!(result, Err(DeviceChangeError::LastFullDevice));

        assert!(last(
            auth.set_device_rights(&first, DeviceRights::Player).await
        ));
        assert!(last(auth.revoke_device(&first).await));

        let second = paired(&auth, "Phone").await.device_id;
        // Only one of two at once gets through
        let (a, b) = switchy_async::join!(
            auth.set_device_rights(&first, DeviceRights::ListenOnly),
            auth.set_device_rights(&second, DeviceRights::ListenOnly),
        );
        assert_ne!(last(a), last(b));

        // A server that everyone may use only keeps it for other devices
        auth.set_require_sign_in(false).await.unwrap();
        let (full, limited) = {
            let devices = auth.inner.active_devices.borrow();
            if devices[&first] == DeviceRights::Full {
                (first, second)
            } else {
                (second, first)
            }
        };
        assert!(last(auth.revoke_device(&full).await));
        assert!(auth.revoke_device(&limited).await.unwrap());
        assert!(auth.revoke_device(&full).await.unwrap());
        assert!(!auth.has_devices());
    }

    #[test_log::test(switchy_async::test)]
    async fn devices_from_before_there_were_rights_have_full_rights() {
        let db = ConfigDatabase {
            database: Arc::new(
                switchy::database_connection::init_sqlite_sqlx(None)
                    .await
                    .unwrap(),
            ),
        };
        MigrationTestBuilder::new(get_sqlite_config_migrations().await.unwrap())
            .with_table_name("__moosicbox_schema_migrations")
            .with_data_before("2026-12-27-140000_add_rights_to_devices", |db| {
                Box::pin(async move {
                    db.insert("auth_devices")
                        .value("id", "old")
                        .value("name", "Old")
                        .value("created", 1)
                        .value("last_used", to_i64(now().as_secs()))
                        .execute(db)
                        .await?;
                    db.insert("client_access_tokens")
                        .value("token", "shared")
                        .value("client_id", "client")
                        .execute(db)
                        .await?;
                    Ok(())
                })
            })
            .run(&*db)
            .await
            .unwrap();

        let auth = DeviceAuth::init(db, None, false).await.unwrap();

        let devices = auth.devices(None).await.unwrap().devices;
        assert_eq!(devices.len(), 2);
        for device in devices {
            assert_eq!(device.rights, DeviceRights::Full, "{}", device.name);
        }
        assert_eq!(
            auth.own_rights(&Principal::Device("old".to_string())),
            Some(DeviceRights::Full)
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_signed_out_device_loses_access_at_once() {
        let auth = auth().await;
        let owner = owner(&auth).await;
        let tokens = paired(&auth, "Phone").await;

        let mut signed_in = auth.signed_in_devices();
        assert!(
            signed_in
                .borrow_and_update()
                .contains_key(&tokens.device_id)
        );

        assert!(auth.revoke_device(&tokens.device_id).await.unwrap());
        assert!(signed_in.has_changed().unwrap());
        assert!(!signed_in.borrow().contains_key(&tokens.device_id));
        assert!(!auth.revoke_device(&tokens.device_id).await.unwrap());

        assert_eq!(auth.verify_access_token(&tokens.access_token), None);
        assert_eq!(
            rejected(auth.refresh(&tokens.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );
        assert!(auth.verify_access_token(&owner.access_token).is_some());
    }

    #[test_log::test(switchy_async::test)]
    async fn a_sign_in_ends_when_it_expires() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let tokens = owner(&auth).await;
        let mut signed_in = auth.signed_in_devices();

        auth.end_expired_sign_ins().await.unwrap();
        assert!(!signed_in.has_changed().unwrap());

        let last_used = now().saturating_sub(REFRESH_TOKEN_TTL).as_secs();
        db.update("auth_devices")
            .value("last_used", to_i64(last_used))
            .where_eq("id", tokens.device_id.as_str())
            .execute(&*db)
            .await
            .unwrap();
        auth.end_expired_sign_ins().await.unwrap();
        assert!(signed_in.borrow_and_update().is_empty());
        assert_eq!(auth.verify_access_token(&tokens.access_token), None);

        for auth in [
            auth,
            DeviceAuth::init(db.clone(), None, false).await.unwrap(),
        ] {
            assert!(auth.signed_in_devices().borrow().is_empty());
            // Nobody signed it out, so the server isn't up for a new owner
            assert!(auth.has_devices());
            assert!(auth.devices(None).await.unwrap().devices[0].expired);
            let pairing = auth.start_pairing("Neighbor", None, LAN).unwrap();
            assert_eq!(
                rejected(auth.poll(&pairing.device_code).await),
                TokenErrorCode::AuthorizationPending
            );
        }

        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        assert!(auth.revoke_device(&tokens.device_id).await.unwrap());
        assert!(!auth.has_devices());
    }

    #[test_log::test(switchy_async::test)]
    async fn a_sign_in_is_good_again_once_the_clock_is_right() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        owner(&auth).await;
        let tokens = paired(&auth, "Display").await;
        let id = tokens.device_id.as_str();
        let set = async |rights| auth.set_device_rights(id, rights).await.unwrap();
        assert!(set(DeviceRights::ListenOnly).await);
        // The device's time is moved instead of the clock
        let last_used = async |time: u64| {
            db.update("auth_devices")
                .value("last_used", to_i64(time))
                .where_eq("id", id)
                .execute(&*db)
                .await
                .unwrap();
            auth.end_expired_sign_ins().await.unwrap();
        };

        last_used(0).await;
        assert_eq!(auth.verify_access_token(&tokens.access_token), None);
        let mut signed_in = auth.signed_in_devices();

        last_used(now().as_secs()).await;
        assert!(signed_in.has_changed().unwrap());
        assert_eq!(
            signed_in.borrow_and_update().get(id),
            Some(&DeviceRights::ListenOnly)
        );
        assert!(auth.verify_access_token(&tokens.access_token).is_some());
        assert!(auth.refresh(&tokens.refresh_token).await.is_ok());
        let devices = auth.devices(None).await.unwrap().devices;
        assert!(devices.iter().all(|device| !device.expired));

        // It doesn't count as an expired one anymore
        assert!(auth.revoke_device(id).await.unwrap());
        assert!(read(&auth.inner.expired_devices).is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn looking_for_expired_sign_ins_brings_no_signed_out_device_back() {
        let auth = auth().await;
        owner(&auth).await;
        let removed = paired(&auth, "Phone").await.device_id;
        let copied = paired(&auth, "Tablet").await;
        let next = auth.refresh(&copied.refresh_token).await.unwrap();
        auth.refresh(&next.refresh_token).await.unwrap();

        let a_while = Duration::from_millis(200);
        // Half way through a removal, a look has to wait. It would still find the device signed in
        let changing = auth.inner.changing_devices.lock().await;
        let mut look = Box::pin(auth.end_expired_sign_ins());
        assert!(timeout(a_while, &mut look).await.is_err());
        assert!(auth.sign_out_device(&removed).await.unwrap());
        drop(changing);
        look.await.unwrap();
        assert!(!auth.is_active(&removed));

        // Half way through a look, a sign-out has to wait. The look may have found the device
        let changing = auth.inner.changing_devices.lock().await;
        let mut reuse = Box::pin(auth.refresh(&copied.refresh_token));
        assert!(timeout(a_while, &mut reuse).await.is_err());
        assert!(auth.is_active(&copied.device_id));
        let mut removal = Box::pin(auth.revoke_device(&next.device_id));
        assert!(timeout(a_while, &mut removal).await.is_err());
        drop(removal);
        drop(changing);
        assert!(reuse.await.is_err());

        auth.end_expired_sign_ins().await.unwrap();
        assert!(!auth.is_active(&copied.device_id));
        assert!(read(&auth.inner.expired_devices).is_empty());
    }

    #[test_log::test(switchy_async::test)]
    async fn nobody_gets_more_rights_when_the_last_full_device_expires() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let full = owner(&auth).await.device_id;
        let limited = paired(&auth, "Display").await;
        assert!(
            auth.set_device_rights(&limited.device_id, DeviceRights::ListenOnly)
                .await
                .unwrap()
        );
        db.update("auth_devices")
            .value("last_used", 0)
            .where_eq("id", full.as_str())
            .execute(&*db)
            .await
            .unwrap();

        auth.end_expired_sign_ins().await.unwrap();

        assert_eq!(
            *auth.signed_in_devices().borrow(),
            BTreeMap::from([(limited.device_id, DeviceRights::ListenOnly)])
        );
        let neighbor = auth.start_pairing("Neighbor", None, LAN).unwrap();
        assert_eq!(
            rejected(auth.poll(&neighbor.device_code).await),
            TokenErrorCode::AuthorizationPending
        );
        let code = lock(&auth.inner.setup_code).code.clone();
        let pairing = auth.start_pairing("Phone", Some(&code), LAN).unwrap();
        let phone = auth.poll(&pairing.device_code).await.unwrap().device_id;
        assert_eq!(
            auth.signed_in_devices().borrow().get(&phone),
            Some(&DeviceRights::Full)
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn expired_tokens_stop_working() {
        let auth = auth().await;
        let tokens = owner(&auth).await;

        let issued = now().as_secs() - ACCESS_TOKEN_TTL.as_secs() - 1;
        let old = auth.sign_access_token(&tokens.device_id, issued).unwrap();
        assert_eq!(auth.verify_access_token(&old), None);

        let db = &auth.inner.db;
        db.update("auth_refresh_tokens")
            .value("expires", to_i64(now().as_secs()) - 1)
            .execute(&**db)
            .await
            .unwrap();
        assert_eq!(
            rejected(auth.refresh(&tokens.refresh_token).await),
            TokenErrorCode::InvalidGrant
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn tampered_and_foreign_tokens_are_refused() {
        let auth = auth().await;
        let tokens = owner(&auth).await;

        let mut tampered = tokens.access_token.clone().into_bytes();
        let i = "v4.public.".len() + 10;
        tampered[i] = if tampered[i] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert_eq!(auth.verify_access_token(&tampered), None);

        // Another server signs with its own key
        let other = DeviceAuth::init(config_db().await, None, false)
            .await
            .unwrap();
        let foreign = owner(&other).await;
        assert_eq!(auth.verify_access_token(&foreign.access_token), None);

        assert_eq!(auth.verify_access_token("not a token"), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_signed_media_address_is_only_good_for_itself() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let url = "http://192.168.1.5:8000/files/media?type=track&id=1&moosicboxProfile=my%20home";
        let sign = |url| auth.sign_media_url(url).unwrap();
        // Everybody can fetch it anyway
        auth.set_require_sign_in(false).await.unwrap();
        assert_eq!(sign(url).as_deref(), Some(url));

        auth.set_require_sign_in(true).await.unwrap();
        let signed = sign(url).unwrap();
        let token = signed.strip_prefix(&format!("{url}&mediaToken=")).unwrap();
        let allows = |path, query: &str| {
            auth.is_signed_media_url(path, &format!("{query}&mediaToken={token}"))
        };

        assert!(allows(
            "/files/media",
            "type=track&id=1&moosicboxProfile=my%20home"
        ));
        // The same, written differently
        assert!(allows(
            "/files/media",
            "id=1&type=track&moosicboxProfile=my+home"
        ));
        for (path, query) in [
            ("/files/media", "type=track&id=2&moosicboxProfile=my%20home"),
            ("/files/media", "type=track&id=1&moosicboxProfile=other"),
            ("/files/media", "type=track&id=1"),
            (
                "/files/media",
                "type=track&id=1&id=2&moosicboxProfile=my%20home",
            ),
            (
                "/files/media/info",
                "type=track&id=1&moosicboxProfile=my%20home",
            ),
            ("/player/play", "type=track&id=1&moosicboxProfile=my%20home"),
        ] {
            assert!(!allows(path, query), "{path}?{query}");
        }

        // It signs nobody in, and an access token opens no file by itself
        assert_eq!(auth.verify_access_token(token), None);
        let access = auth.sign_in("Phone").await.unwrap().access_token;
        assert!(!auth.is_signed_media_url("/files/media", &format!("mediaToken={access}")));

        // A renderer plays on when the server is started again
        let query = signed.split_once('?').unwrap().1;
        let restarted = DeviceAuth::init(db, None, false).await.unwrap();
        assert!(restarted.is_signed_media_url("/files/media", query));

        let expired = auth.sign_media_url_until(url, now()).unwrap().unwrap();
        let query = expired.split_once('?').unwrap().1;
        assert!(!auth.is_signed_media_url("/files/media", query));
    }

    #[test_log::test(switchy_async::test)]
    async fn only_addresses_of_files_are_signed() {
        let auth = auth().await;
        auth.set_require_sign_in(true).await.unwrap();

        for url in [
            "http://server:8000/player/play?id=1",
            "http://server:8000/files/../player/play?id=1",
            "/files/media?id=1",
            "nonsense",
        ] {
            assert_eq!(auth.sign_media_url(url).unwrap(), None, "{url}");
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn sign_in_survives_a_restart() {
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        let tokens = owner(&auth).await;
        auth.set_require_sign_in(true).await.unwrap();

        let restarted = DeviceAuth::init(db, None, false).await.unwrap();

        assert!(restarted.require_sign_in());
        assert!(restarted.has_devices());
        assert_eq!(
            restarted.verify_access_token(&tokens.access_token),
            Some(tokens.device_id.clone())
        );
        restarted.refresh(&tokens.refresh_token).await.unwrap();
    }

    #[test_log::test(switchy_async::test)]
    async fn requests_sign_in_with_any_kind_of_token() {
        let db = config_db().await;
        db.insert("client_access_tokens")
            .value("token", "magic-link-token")
            .value("client_id", "client")
            .execute(&*db)
            .await
            .unwrap();
        let auth = DeviceAuth::init(db, Some("static-secret".to_string()), false)
            .await
            .unwrap();
        assert!(
            auth.require_sign_in(),
            "a static token always requires sign-in"
        );
        let tokens = owner(&auth).await;

        let check = |token: &'static str| {
            let auth = auth.clone();
            async move {
                let grant = auth.authenticate(Some(token), None).await.unwrap();
                grant.map(|grant| grant.principal)
            }
        };
        assert_eq!(check("static-secret").await, Some(Principal::StaticToken));
        assert_eq!(
            check("magic-link-token").await,
            Some(Principal::SharedToken(shared_token_id("magic-link-token")))
        );
        assert_eq!(check("static-secreT").await, None);
        assert_eq!(check("v4.public.nope").await, None);
        assert_eq!(
            auth.authenticate(Some(&tokens.access_token), None)
                .await
                .unwrap()
                .map(|grant| grant.principal),
            Some(Principal::Device(tokens.device_id))
        );
        assert_eq!(
            auth.authenticate(None, crate::internal_auth_secret())
                .await
                .unwrap()
                .map(|grant| grant.principal),
            Some(Principal::Internal)
        );
        assert_eq!(auth.authenticate(None, Some("guess")).await.unwrap(), None);
        assert_eq!(auth.authenticate(None, None).await.unwrap(), None);
    }

    #[test_log::test]
    fn only_direct_requests_from_the_local_network_count_as_local() {
        let lan = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)));
        assert!(PairingOrigin::new(lan, true).local_network);
        assert!(!PairingOrigin::new(lan, false).local_network);
        assert!(!PairingOrigin::new(None, true).local_network);
        assert!(!PairingOrigin::new(REMOTE.address, true).local_network);

        for local in [
            "127.0.0.1",
            "192.168.0.2",
            "172.16.4.4",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(is_local_network_address(local.parse().unwrap()), "{local}");
        }
        for remote in ["8.8.8.8", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(
                !is_local_network_address(remote.parse().unwrap()),
                "{remote}"
            );
        }
    }

    #[test_log::test]
    fn codes_use_the_unambiguous_letters() {
        for _ in 0..100 {
            let code = random_code().unwrap();
            assert_eq!(code.len(), CODE_LENGTH);
            assert!(code.bytes().all(|c| CODE_ALPHABET.contains(&c)), "{code}");
        }
        assert_eq!(normalize_code(" bcdf-ghjk "), "BCDFGHJK");
        assert_eq!(format_code("BCDFGHJK"), "BCDF-GHJK");
    }

    #[test_log::test(switchy_async::test)]
    async fn a_token_from_magic_links_is_listed_and_can_be_revoked() {
        let db = config_db().await;
        for (token, host) in [("old", None), ("new", Some("https://tunnel.example.com"))] {
            db.insert("client_access_tokens")
                .value("token", token)
                .value("client_id", token)
                .value("host", host)
                .execute(&*db)
                .await
                .unwrap();
        }
        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        let revoked = Arc::new(Mutex::new(vec![]));
        auth.on_shared_token_revoked({
            let revoked = revoked.clone();
            move |token| lock(&revoked).push(token.to_string())
        });

        let grant = auth.authenticate(Some("old"), None).await.unwrap().unwrap();
        let mut devices = auth
            .devices(grant.principal.device_id())
            .await
            .unwrap()
            .devices;
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            devices
                .iter()
                .map(|x| (x.name.as_str(), x.shared, x.current))
                .collect::<Vec<_>>(),
            [
                ("Magic links", true, true),
                ("Magic links through tunnel.example.com", true, false),
            ]
        );
        assert!(devices[0].created > 1_700_000_000);
        assert!(!format!("{devices:?}").contains("old"));

        assert!(auth.revoke_device(&devices[0].id).await.unwrap());
        assert!(!auth.revoke_device(&devices[0].id).await.unwrap());
        assert_eq!(*lock(&revoked), ["old"]);
        assert_eq!(auth.authenticate(Some("old"), None).await.unwrap(), None);
        assert!(
            auth.authenticate(Some("new"), None)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(auth.devices(None).await.unwrap().devices.len(), 1);
    }

    #[test_log::test(switchy_async::test)]
    async fn only_a_new_server_requires_sign_in_by_default() {
        // Never ran before
        let db = config_db().await;
        let auth = DeviceAuth::init(db.clone(), None, false).await.unwrap();
        assert!(auth.require_sign_in());

        // Turning it off is remembered
        auth.set_require_sign_in(false).await.unwrap();
        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        assert!(!auth.require_sign_in());

        // An app uses its own server without signing in
        let auth = DeviceAuth::init(config_db().await, None, true)
            .await
            .unwrap();
        assert!(!auth.require_sign_in());

        for (chosen, required) in [(None, false), (Some(0), false), (Some(1), true)] {
            let db = ConfigDatabase {
                database: Arc::new(
                    switchy::database_connection::init_sqlite_sqlx(None)
                        .await
                        .unwrap(),
                ),
            };
            MigrationTestBuilder::new(get_sqlite_config_migrations().await.unwrap())
                .with_table_name("__moosicbox_schema_migrations")
                .with_data_before("2026-12-27-130000_keep_sign_in_setting", move |db| {
                    Box::pin(async move {
                        db.insert("identity")
                            .value("id", "server")
                            .execute(db)
                            .await?;
                        if let Some(chosen) = chosen {
                            db.insert("auth_settings")
                                .value("require_sign_in", chosen)
                                .execute(db)
                                .await?;
                        }
                        Ok(())
                    })
                })
                .run(&*db)
                .await
                .unwrap();

            let auth = DeviceAuth::init(db, None, false).await.unwrap();
            assert_eq!(auth.require_sign_in(), required, "{chosen:?}");
        }
    }
}
