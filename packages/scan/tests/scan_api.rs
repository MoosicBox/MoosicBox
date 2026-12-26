//! The scan API's routes, on a `SQLite` library database.

#![cfg(all(feature = "api", feature = "local"))]

use std::{path::Path, sync::Arc};

use actix_web::{App, http::StatusCode, test, web};
use moosicbox_scan::{
    api::bind_services,
    db::replace_scan_issues,
    models::api::{ApiScanIssue, ApiScanIssueKind, ApiScanIssues},
    report::{ScanIssue, ScanIssueKind},
};
use pretty_assertions::assert_eq;
use switchy_database::profiles::{LibraryDatabase, PROFILES};

/// A profile of its own with a migrated library database.
async fn profile(name: &str) -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    PROFILES.add_fetch(name, Arc::new(db))
}

/// Keeps `count` files as left out by scans.
async fn leave_out(db: &LibraryDatabase, count: usize) {
    let issues = (0..count)
        .map(|i| {
            let kind = if i % 2 == 0 {
                ScanIssueKind::Failed
            } else {
                ScanIssueKind::Skipped
            };
            ScanIssue::new(Path::new(&format!("/music/{i:04}.flac")), kind, "Why")
        })
        .collect::<Vec<_>>();
    replace_scan_issues(db, |_| true, &issues).await.unwrap();
}

fn get(query: &str) -> test::TestRequest {
    test::TestRequest::get().uri(&format!("/scan/issues{query}"))
}

#[actix_web::test]
async fn issues_are_listed_up_to_the_limit_with_their_total() {
    const PROFILE: &str = "scan_issues_limit";
    let db = profile(PROFILE).await;
    let app = test::init_service(App::new().service(bind_services(web::scope("/scan")))).await;
    let issues = async |query: &str| -> ApiScanIssues {
        let request = get(query).insert_header(("moosicbox-profile", PROFILE));
        let response = test::call_service(&app, request.to_request()).await;
        assert_eq!(response.status(), StatusCode::OK, "{query}");
        test::read_body_json(response).await
    };

    assert_eq!(issues("").await, ApiScanIssues::default());

    leave_out(&db, 1003).await;
    let first = issues("?limit=2").await;
    assert_eq!(
        first,
        ApiScanIssues {
            issues: vec![
                ApiScanIssue {
                    path: "/music/0000.flac".to_string(),
                    kind: ApiScanIssueKind::Failed,
                    reason: "Why".to_string(),
                },
                ApiScanIssue {
                    path: "/music/0001.flac".to_string(),
                    kind: ApiScanIssueKind::Skipped,
                    reason: "Why".to_string(),
                },
            ],
            total: 1003,
        }
    );
    // 100 unless asked otherwise, and never more than 1000
    for (query, listed) in [
        ("", 100),
        ("?limit=0", 0),
        ("?limit=1000", 1000),
        ("?limit=5000", 1000),
    ] {
        let answer = issues(query).await;
        assert_eq!(
            (answer.issues.len(), answer.total),
            (listed, 1003),
            "{query}"
        );
    }

    for query in ["?limit=-1", "?limit=many"] {
        let request = get(query).insert_header(("moosicbox-profile", PROFILE));
        let response = test::call_service(&app, request.to_request()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
    }
}

/// They hold paths on the server, so only requests made to it directly get
/// them, and only those of the profile they're for.
#[actix_web::test]
async fn issues_are_only_for_direct_requests_of_a_profile() {
    const PROFILE: &str = "scan_issues_readers";
    const OTHER: &str = "scan_issues_other_readers";
    leave_out(&profile(PROFILE).await, 1).await;
    profile(OTHER).await;
    let app = test::init_service(App::new().service(bind_services(web::scope("/scan")))).await;
    let status = async |request: test::TestRequest| {
        test::call_service(&app, request.to_request())
            .await
            .status()
    };
    let of = |profile| get("").insert_header(("moosicbox-profile", profile));

    assert_eq!(status(of(PROFILE)).await, StatusCode::OK);
    let tunnel = of(PROFILE).insert_header(("user-agent", "MOOSICBOX_TUNNEL"));
    let response = test::call_service(&app, tunnel.to_request()).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = test::read_body(response).await;
    assert!(!String::from_utf8_lossy(&body).contains("/music"));

    assert_eq!(status(get("")).await, StatusCode::BAD_REQUEST);
    assert_eq!(status(of("nobody")).await, StatusCode::BAD_REQUEST);
    let other = test::call_service(&app, of(OTHER).to_request()).await;
    let other: ApiScanIssues = test::read_body_json(other).await;
    assert_eq!(other, ApiScanIssues::default());
}
