//! Who a request acts for, end to end: the endpoints with their guards, the
//! token tables and the WebSocket server.

#![allow(clippy::future_not_send)]

use actix_web::{
    App,
    dev::ServiceResponse,
    http::{StatusCode, header},
    test::{TestRequest, init_service, read_body_json, try_call_service},
};
use serde_json::Value;
use switchy_async::sync::{Mutex, mpsc};
use switchy_database::{
    DatabaseValue,
    schema::{Column, DataType, create_table},
};

use crate::{
    WS_SERVER_HANDLE, api,
    auth::hash_token,
    db,
    ws::{self, ConnectionRole, Msg},
};

/// The database and the WebSocket server are process-wide, so tests take
/// turns.
static TURN: std::sync::LazyLock<Mutex<()>> = std::sync::LazyLock::new(|| Mutex::new(()));

/// Two registered servers, `mine` and `victim`, each with an access token
/// and a signature token, and each connected to the tunnel server.
struct Servers {
    mine: mpsc::Receiver<Msg>,
    victim: mpsc::Receiver<Msg>,
}

async fn token_table(database: &dyn switchy_database::Database, name: &str, key: &str) {
    let text = |name: &str| Column {
        name: name.to_string(),
        nullable: name == "expires",
        auto_increment: false,
        data_type: DataType::Text,
        default: None,
    };
    let time = |name: &str| Column {
        default: Some(DatabaseValue::Now),
        ..text(name)
    };
    create_table(name)
        .column(text(key))
        .column(text(if name == "connections" {
            "tunnel_ws_id"
        } else {
            "client_id"
        }))
        .column(text("expires"))
        .column(time("created"))
        .column(time("updated"))
        .primary_key(key)
        .execute(database)
        .await
        .unwrap();
}

async fn servers() -> Servers {
    let database = switchy_database_connection::init_sqlite_sqlx(None)
        .await
        .unwrap();
    token_table(&*database, "connections", "client_id").await;
    token_table(&*database, "signature_tokens", "token_hash").await;
    token_table(&*database, "client_access_tokens", "token_hash").await;
    token_table(&*database, "magic_tokens", "magic_token_hash").await;
    db::DB.lock().await.replace(database);

    let service = ws::server::service::Service::new(ws::server::WsServer::new());
    let handle = service.handle();
    drop(service.start());
    WS_SERVER_HANDLE.write().await.replace(handle.clone());

    let mut receivers = vec![];
    for id in ["mine", "victim"] {
        db::insert_client_access_token(id, &hash_token(&format!("{id}-access")))
            .await
            .unwrap();
        db::insert_signature_token(id, &hash_token(&format!("{id}-signature")))
            .await
            .unwrap();
        let (tx, rx) = mpsc::unbounded();
        let role = ConnectionRole::Sender {
            client_counts: false,
        };
        handle.connect(id, role, tx).await.unwrap();
        receivers.push(rx);
    }
    let victim = receivers.pop().unwrap();
    let mine = receivers.pop().unwrap();
    Servers { mine, victim }
}

/// The status `request` is answered with, or `None` when it was passed on to
/// a server, which never answers here.
async fn status(request: TestRequest) -> Option<StatusCode> {
    let answer = tokio::time::timeout(std::time::Duration::from_millis(500), call(request)).await;
    answer.ok().map(|(status, _)| status)
}

async fn call(request: TestRequest) -> (StatusCode, Option<Value>) {
    let app = init_service(
        App::new()
            .service(ws::api::websocket)
            .service(api::auth_magic_token_endpoint)
            .service(api::auth_register_client_endpoint)
            .service(api::auth_signature_token_endpoint)
            .service(api::auth_validate_signature_token_endpoint)
            .service(api::media_endpoint)
            .service(api::artist_cover_endpoint)
            .service(api::album_cover_endpoint)
            .service(api::tunnel_endpoint),
    )
    .await;
    match try_call_service(&app, request.to_request()).await {
        Ok(response) => {
            let status = ServiceResponse::status(&response);
            let body = if status == StatusCode::OK {
                Some(read_body_json(response).await)
            } else {
                None
            };
            (status, body)
        }
        Err(error) => (error.as_response_error().status_code(), None),
    }
}

fn get(uri: &str) -> TestRequest {
    TestRequest::get().uri(uri)
}

fn post(uri: &str, authorization: &str) -> TestRequest {
    TestRequest::post()
        .uri(uri)
        .insert_header((header::AUTHORIZATION, authorization))
}

fn upgrade(uri: &str) -> TestRequest {
    get(uri)
        .insert_header((header::CONNECTION, "upgrade"))
        .insert_header((header::UPGRADE, "websocket"))
        .insert_header((header::SEC_WEBSOCKET_VERSION, "13"))
        .insert_header((header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ=="))
}

/// Every way of naming two servers in one query.
const TWO_CLIENT_IDS: [&str; 5] = [
    "clientid=mine&clientId=victim",
    "clientId=mine&clientId=victim",
    "CLIENTID=mine&clientId=victim",
    "client%49d=mine&clientId=victim",
    "clientId=mine&clientId=mine",
];

#[actix_web::test]
async fn a_request_naming_two_servers_is_refused() {
    let _turn = TURN.lock().await;
    let mut servers = servers().await;

    for ids in TWO_CLIENT_IDS {
        let signed = format!("{ids}&signature=mine-signature");
        let requests = [
            post(&format!("/menu/albums?{ids}"), "Bearer mine-access"),
            post(
                &format!("/auth/signature-token?{ids}"),
                "Bearer mine-access",
            ),
            post(
                &format!("/auth/magic-token?magicToken=magic&{ids}"),
                "Bearer mine-access",
            ),
            get(&format!("/files/media?{signed}")),
            get(&format!("/files/artists/1/300x300?{signed}")),
            get(&format!("/files/albums/1/300x300?{signed}")),
            post(&format!("/auth/validate-signature-token?{signed}"), ""),
            upgrade(&format!("/ws?{signed}")),
            upgrade(&format!("/ws?{signed}&sender=true")),
        ];
        for (i, request) in requests.into_iter().enumerate() {
            assert_eq!(
                status(request).await,
                Some(StatusCode::BAD_REQUEST),
                "request {i} with {ids}"
            );
        }
    }

    assert!(servers.victim.try_recv().is_err());
    assert!(servers.mine.try_recv().is_err());
}

#[actix_web::test]
async fn a_request_goes_to_the_server_its_token_is_for() {
    let _turn = TURN.lock().await;
    let mut servers = servers().await;

    for id in ["clientId=mine", "clientid=mine"] {
        for request in [
            post(&format!("/menu/albums?{id}"), "Bearer mine-access"),
            // How servers and players have always sent it
            post(&format!("/menu/albums?{id}"), "mine-access"),
            get(&format!("/files/media?{id}&signature=mine-signature")),
        ] {
            assert_eq!(status(request).await, None, "{id}");
            assert!(servers.mine.try_recv().is_ok(), "{id}");
        }
    }

    for request in [
        post("/menu/albums?clientId=victim", "Bearer mine-access"),
        post("/menu/albums?clientId=victim", "Bearer victim-signature"),
        post("/menu/albums", "Bearer mine-access"),
        get("/files/media?clientId=victim&signature=mine-signature"),
        get("/files/media?clientId=victim&signature=victim-access"),
        get("/files/media?signature=mine-signature"),
        upgrade("/ws?clientId=victim&signature=mine-signature"),
        upgrade("/ws?clientId=victim"),
    ] {
        assert_eq!(status(request).await, Some(StatusCode::UNAUTHORIZED));
    }
    assert!(servers.victim.try_recv().is_err());
}

#[actix_web::test]
async fn a_signature_token_makes_no_more_tokens() {
    let _turn = TURN.lock().await;
    let _servers = servers().await;

    for uri in [
        "/auth/signature-token?clientId=mine&signature=mine-signature",
        "/auth/magic-token?clientId=mine&magicToken=magic&signature=mine-signature",
    ] {
        assert_eq!(
            status(TestRequest::post().uri(uri)).await,
            Some(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            status(post(uri, "Bearer mine-signature")).await,
            Some(StatusCode::UNAUTHORIZED)
        );
    }
}

#[actix_web::test]
async fn a_new_signature_token_is_for_the_server_that_asked() {
    let _turn = TURN.lock().await;
    let _servers = servers().await;

    let (status, body) = call(post(
        "/auth/signature-token?clientId=mine",
        "Bearer mine-access",
    ))
    .await;
    assert_eq!(status, StatusCode::OK);
    let hash = hash_token(body.unwrap()["token"].as_str().unwrap());
    assert!(db::valid_signature_token("mine", &hash).await.unwrap());
    assert!(!db::valid_signature_token("victim", &hash).await.unwrap());
}

#[actix_web::test]
async fn a_registered_client_id_cannot_be_registered_again() {
    let _turn = TURN.lock().await;
    let _servers = servers().await;
    let authorization = format!("Bearer {}", env!("TUNNEL_ACCESS_TOKEN"));

    assert_eq!(
        status(post(
            "/auth/register-client?clientId=victim",
            &authorization
        ))
        .await,
        Some(StatusCode::CONFLICT)
    );
    assert_eq!(
        status(post("/auth/register-client?clientId=new", &authorization)).await,
        Some(StatusCode::OK)
    );
}

#[actix_web::test]
async fn a_server_connects_with_its_access_token() {
    let _turn = TURN.lock().await;
    let _servers = servers().await;
    let sender = |uri: &str, token: &str| {
        upgrade(uri).insert_header((header::AUTHORIZATION, format!("Bearer {token}")))
    };
    let both = "/ws?clientId=mine&sender=true&signature=mine-signature";
    let switched_on = Some(StatusCode::SWITCHING_PROTOCOLS);
    let refused = Some(StatusCode::UNAUTHORIZED);

    assert_eq!(status(sender(both, "mine-access")).await, switched_on);
    assert_eq!(status(sender(both, "victim-access")).await, refused);
    assert_eq!(status(sender(both, "mine-signature")).await, refused);
    assert_eq!(
        status(sender("/ws?clientId=victim&sender=true", "mine-access")).await,
        refused
    );
    // Servers from before they sent their access token
    assert_eq!(status(upgrade(both)).await, switched_on);

    let client = "/ws?clientId=mine&signature=mine-signature";
    assert_eq!(status(upgrade(client)).await, switched_on);
}
