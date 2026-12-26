//! Health check client simulator for monitoring server status.
//!
//! This module provides a health checker that periodically verifies the server's
//! health status by making HTTP requests to the health endpoint and validating
//! the responses.

use std::time::Duration;

use plan::{HealthCheckInteractionPlan, Interaction};
use serde_json::Value;
use simvar::{Sim, plan::InteractionPlan as _, switchy::time::simulator::step_multiplier};
use switchy_async::time::sleep;

pub mod plan;

use crate::{
    http::{headers_contains_in_order, http_request, parse_http_response},
    try_connect,
};

/// Starts the health checker client in the simulation.
///
/// The health checker periodically verifies the server's health status.
pub fn start(sim: &mut impl Sim) {
    let mut plan = HealthCheckInteractionPlan::new().with_gen_interactions(1000);

    sim.client("HealthCheck", async move {
        loop {
            while let Some(interaction) = plan.step() {
                perform_interaction(interaction).await?;
                sleep(Duration::from_secs(step_multiplier() * 60)).await;
            }

            plan.gen_interactions(1000);
        }
    });
}

async fn perform_interaction(
    interaction: &Interaction,
) -> Result<(), Box<dyn std::error::Error + Send>> {
    log::debug!("perform_interaction: interaction={interaction:?}");

    match interaction {
        Interaction::Sleep(duration) => {
            log::debug!("perform_interaction: sleeping for duration={duration:?}");
            sleep(*duration).await;
        }
        Interaction::HealthCheck(host) => {
            log::debug!("perform_interaction: checking health for host={host}");
            health_check(host).await?;
        }
    }

    Ok(())
}

/// Checks that the server at `host` answers as a healthy one does, waiting for it to start.
///
/// # Errors
///
/// * If there is no healthy answer within 10,000 steps of the simulation
///
/// # Panics
///
/// * If the server's answer is not that of a healthy one
pub async fn health_check(host: &str) -> Result<(), Box<dyn std::error::Error + Send>> {
    // Each run has its own step multiplier
    let timeout = 10 * step_multiplier();

    switchy_async::select! {
        resp = assert_health(host) => {
            resp?;
        }
        () = sleep(Duration::from_secs(timeout)) => {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("Failed to get healthy response within {timeout} seconds")
            )) as Box<dyn std::error::Error + Send>);
        }
    }

    Ok(())
}

#[allow(clippy::cognitive_complexity)]
async fn assert_health(host: &str) -> Result<(), Box<dyn std::error::Error + Send>> {
    let response = loop {
        log::debug!("[Client] Connecting to server...");
        let mut stream = match try_connect(host, 1).await {
            Ok(stream) => stream,
            Err(e) => {
                log::error!("[Client] Failed to connect to server: {e:?}");
                sleep(Duration::from_millis(step_multiplier())).await;
                continue;
            }
        };
        log::debug!("[Client] Connected!");

        let resp = match http_request("GET", &mut stream, "/health").await {
            Ok(resp) => resp,
            Err(e) => {
                log::error!("failed to make http_request: {e:?}");
                continue;
            }
        };
        log::debug!("Received response={resp}");

        match parse_http_response(&resp) {
            Ok(resp) => break resp,
            Err(e) => {
                log::debug!("Received error response={e}");
            }
        }
    };

    moosicbox_assert::assert_or_panic!(
        response.status_code == 200,
        "expected successful 200 response, get {}",
        response.status_code
    );
    moosicbox_assert::assert_or_panic!(
        headers_contains_in_order(
            &[
                (
                    "access-control-allow-credentials".to_string(),
                    "true".to_string()
                ),
                ("connection".to_string(), "close".to_string()),
                ("content-length".to_string(), "66".to_string()),
                ("content-type".to_string(), "application/json".to_string()),
                (
                    "vary".to_string(),
                    "Origin, Access-Control-Request-Method, Access-Control-Request-Headers"
                        .to_string()
                ),
            ],
            &response.headers
        ),
        "unexpected headers in response: {:?}",
        response.headers
    );
    let json: Value = serde_json::from_str(&response.body).unwrap();
    moosicbox_assert::assert_or_panic!(json.is_object(), "expected json object response");
    moosicbox_assert::assert_or_panic!(
        json.get("healthy").and_then(Value::as_bool) == Some(true),
        "expected healthy response"
    );
    moosicbox_assert::assert_or_panic!(json.get("hash").is_some(), "expected git hash in response");
    moosicbox_assert::assert_or_panic!(
        json.get("hash").unwrap().as_str().unwrap().len() == 40,
        "expected git hash to be 40 chars"
    );

    Ok(())
}
