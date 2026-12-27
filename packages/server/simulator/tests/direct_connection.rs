//! Whole simulations of the app reaching the server directly, several seeds each. Every run is
//! replayed, and must do the same again.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use moosicbox_app_state::AppState;
use moosicbox_auth_models::{
    DEVICE_AUTHORIZATION_PATH, DeviceAuthorizationRequest, DeviceAuthorizationResponse, TOKEN_PATH,
    TokenRequest, TokenResponse,
};
use moosicbox_direct_connection::{
    DirectClient, OpenError, PeerAddr, SecretKey,
    pairing::{DEVICE_KEY_PATH, DeviceKey, ServerKey},
};
use moosicbox_server_simulator::{
    client::{fault_injector::bounce_server, health_checker::health_check},
    handle_actions,
    host::moosicbox_server::{self, HOST, PORT},
};
use simvar::{Sim, SimBootstrap, SimConfig, SimResult, switchy::random::rng};
use switchy_async::time::sleep;
use switchy_connect::p2p::P2pBackend;
use switchy_env::simulator::set_var;
use switchy_p2p::{
    EndpointConfig,
    simulator::{SimEndpoint, SimEndpointConfig, node_hint},
};

const RUNS: usize = 4;

const APP_KEY: [u8; 32] = [2; 32];
const STRANGER_KEY: [u8; 32] = [3; 32];

/// A device on the machine the calling code runs on.
fn device(key: [u8; 32]) -> DirectClient {
    let key = SecretKey::from_bytes(&key);
    let endpoint =
        SimEndpoint::bind(SimEndpointConfig::here(EndpointConfig::new(key.clone()))).unwrap();
    DirectClient::new(key, P2pBackend::new(endpoint))
}

/// Signs the app in to the server, exchanges keys with it, and returns where to connect to it.
async fn pair(key: [u8; 32]) -> PeerAddr {
    let http = switchy_http::Client::new();
    let url = format!("http://{HOST}:{PORT}");

    let request = DeviceAuthorizationRequest {
        name: "Phone".to_string(),
        setup_code: None,
    };
    let pairing: DeviceAuthorizationResponse = http
        .post(&format!("{url}{DEVICE_AUTHORIZATION_PATH}"))
        .json(&request)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tokens: TokenResponse = http
        .post(&format!("{url}{TOKEN_PATH}"))
        .json(&TokenRequest::device_code(pairing.device_code))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let server: ServerKey = http
        .put(&format!("{url}{DEVICE_KEY_PATH}"))
        .header("authorization", &format!("Bearer {}", tokens.access_token))
        .json(&DeviceKey::new(
            &SecretKey::from_bytes(&key),
            &tokens.device_id,
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    PeerAddr::new(server.public_key).with_hint(node_hint(HOST))
}

/// Has the app ask the server for its health, until it answers.
async fn assert_healthy(app: &AppState) {
    let profile = BTreeMap::from([("moosicbox-profile".to_string(), "master".to_string())]);
    let mut attempts = 0;
    let health = loop {
        match app
            .api_proxy_get("health".to_string(), Some(profile.clone()))
            .await
        {
            Ok(health) => break health,
            Err(e) => {
                attempts += 1;
                assert!(attempts < 100, "the app can't reach the server: {e:?}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    };
    assert_eq!(health["healthy"], true, "{health}");
}

struct Direct {
    completed: Arc<AtomicUsize>,
}

impl SimBootstrap for Direct {
    fn build_sim(&self, mut config: SimConfig) -> SimConfig {
        *config.duration(Duration::from_secs(60))
    }

    fn on_start(&self, sim: &mut impl Sim) {
        moosicbox_server::start(sim);

        let completed = self.completed.clone();
        sim.client("App", async move {
            health_check(&format!("{HOST}:{PORT}")).await?;
            let client = device(APP_KEY);

            // Off until it's turned on
            let nobody = SecretKey::from_bytes(&STRANGER_KEY).public();
            let server = PeerAddr::new(nobody).with_hint(node_hint(HOST));
            let refused = client.open(server).await;
            assert!(
                matches!(refused, Err(OpenError::Unreachable(_))),
                "{refused:?}"
            );
            set_var("DIRECT_CONNECTIONS", "true");
            restart_server().await;

            let server = pair(APP_KEY).await;
            let connection = client.open(server.clone()).await.unwrap();
            let app = AppState::new();
            *app.api_url.write().await = Some(connection.url());
            assert_healthy(&app).await;

            let refused = device(STRANGER_KEY).open(server).await;
            assert!(
                matches!(refused, Err(OpenError::UnknownDevice)),
                "{refused:?}"
            );

            // The simulated server forgets everything when it restarts, so that the two are
            // strangers and have to pair again
            restart_server().await;
            let connection = client.open(pair(APP_KEY).await).await.unwrap();
            *app.api_url.write().await = Some(connection.url());
            assert_healthy(&app).await;

            completed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
    }

    fn on_step(&self, sim: &mut impl Sim) {
        handle_actions(sim);
    }
}

async fn restart_server() {
    bounce_server(rng().gen_bool(0.5)).await;
    // The host restarts between two steps
    sleep(Duration::from_millis(2)).await;
    health_check(&format!("{HOST}:{PORT}")).await.unwrap();
}

#[test]
fn the_app_reaches_the_server_once_it_is_turned_on() {
    for (name, value) in [
        ("ENABLE_ASSERT", "1"),
        ("NO_TUI", "1"),
        ("SIMULATOR_MAX_PARALLEL", "1"),
        ("SIMULATOR_RUNS", "4"),
        ("SIMULATOR_SEED", "1"),
        // A step of most other lengths is longer than the timeouts of a connection
        ("SIMULATOR_STEP_MULTIPLIER", "1"),
        ("SIMULATOR_VERIFY_DETERMINISM", "1"),
    ] {
        // SAFETY: this is the only test of this process, and no other thread runs yet
        unsafe { std::env::set_var(name, value) };
    }

    let completed = Arc::new(AtomicUsize::new(0));
    let results = simvar::run_simulation(Direct {
        completed: completed.clone(),
    })
    .unwrap();

    assert_eq!(results.len(), RUNS);
    for result in &results {
        assert!(matches!(result, SimResult::Success { .. }), "{result}");
    }
    // Each run and its replay
    assert_eq!(completed.load(Ordering::SeqCst), 2 * RUNS);
}
