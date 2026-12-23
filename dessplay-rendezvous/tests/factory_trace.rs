//! Integration tests for Houseguest v2's bounded in-memory trace buffer and
//! pre-session one-shot `FetchFactoryTrace` on `dessplay-rendezvous`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::{Harness, PASSWORD};
use dessplay_core::net::message::{PROTOCOL_VERSION, ServerControl, WireMessage};
use dessplay_core::net::sim::{EndpointId, SimTransport};
use dessplay_core::net::{Connector, Presence, Role, Transport, TransportEvent};
use dessplay_core::types::{Epoch, UserId};
use dessplay_core::wire;

async fn dial(h: &Harness, name: &str) -> SimTransport {
    h.net
        .connector(&EndpointId::new(name), &h.server_id)
        .connect()
        .await
        .unwrap()
}

async fn send_ctrl(conn: &SimTransport, msg: &ServerControl) {
    let bytes = wire::encode(&WireMessage::Control(msg.clone())).unwrap();
    conn.send_control(&bytes).await.unwrap();
}

async fn recv_ctrl(conn: &SimTransport) -> Option<ServerControl> {
    loop {
        match tokio::time::timeout(Duration::from_secs(2), conn.recv()).await {
            Ok(Ok(TransportEvent::Control(bytes))) => {
                let WireMessage::Control(msg) = wire::decode(&bytes).unwrap();
                return Some(msg);
            }
            Ok(Ok(TransportEvent::Closed { .. })) | Ok(Err(_)) | Err(_) => return None,
            Ok(Ok(_)) => continue,
        }
    }
}

#[tokio::test(start_paused = true)]
async fn pre_session_fetch_returns_buffered_chunks_without_kicking_live_user() {
    let h = Harness::new(1);

    // 1. Live client "quickshot" connects normally and sends 2 trace batches.
    let live = dial(&h, "quickshot-live").await;
    send_ctrl(
        &live,
        &ServerControl::Auth {
            username: UserId::new("quickshot"),
            password: PASSWORD.into(),
            role: Role::Interactive,
            epoch: Epoch(0),
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await;
    assert!(matches!(
        recv_ctrl(&live).await,
        Some(ServerControl::AuthOk { .. })
    ));
    assert!(matches!(
        recv_ctrl(&live).await,
        Some(ServerControl::PeerList { .. })
    ));

    // Send 2 valid batches + 1 oversized batch (>32 KiB, must be dropped).
    send_ctrl(
        &live,
        &ServerControl::FactoryTraceBatch {
            session_id: 77,
            seq: 1,
            first_wall_ms: 1_000,
            last_wall_ms: 2_000,
            payload: vec![1, 2, 3],
        },
    )
    .await;
    send_ctrl(
        &live,
        &ServerControl::FactoryTraceBatch {
            session_id: 77,
            seq: 2,
            first_wall_ms: 5_000,
            last_wall_ms: 6_000,
            payload: vec![4, 5, 6, 7],
        },
    )
    .await;
    send_ctrl(
        &live,
        &ServerControl::FactoryTraceBatch {
            session_id: 77,
            seq: 3,
            first_wall_ms: 7_000,
            last_wall_ms: 8_000,
            payload: vec![9u8; 32 * 1024 + 1],
        },
    )
    .await;

    tokio::time::advance(Duration::from_millis(200)).await;
    tokio::task::yield_now().await;

    // 2. Operator runs pre-session FetchFactoryTrace while quickshot is LIVE.
    let fetcher = dial(&h, "operator-fetch-1").await;
    send_ctrl(
        &fetcher,
        &ServerControl::FetchFactoryTrace {
            password: PASSWORD.into(),
            protocol_version: PROTOCOL_VERSION,
            target: UserId::new("quickshot"),
            since_wall_ms: None,
        },
    )
    .await;

    let mut received = Vec::new();
    let mut total_reported = None;
    while let Some(msg) = recv_ctrl(&fetcher).await {
        match msg {
            ServerControl::FactoryTraceDumpChunk {
                session_id,
                seq,
                first_wall_ms,
                last_wall_ms,
                payload,
            } => received.push((session_id, seq, first_wall_ms, last_wall_ms, payload)),
            ServerControl::FactoryTraceDumpEnd {
                target,
                total_chunks,
            } => {
                assert_eq!(target, UserId::new("quickshot"));
                total_reported = Some(total_chunks);
                break;
            }
            other => panic!("unexpected pre-session response: {other:?}"),
        }
    }
    fetcher.close("done").await;

    assert_eq!(total_reported, Some(2));
    assert_eq!(
        received,
        vec![
            (77, 1, 1_000, 2_000, vec![1, 2, 3]),
            (77, 2, 5_000, 6_000, vec![4, 5, 6, 7]),
        ]
    );

    // 3. Prove `live` was NEVER kicked or spammed with PeerList noise!
    send_ctrl(&live, &ServerControl::TimeSyncRequest { client_send: 42 }).await;
    assert!(
        matches!(
            recv_ctrl(&live).await,
            Some(ServerControl::TimeSyncResponse {
                client_send: 42,
                ..
            })
        ),
        "live user connection must remain alive and undisturbed after FetchFactoryTrace"
    );

    // 4. Live user disconnects cleanly; trace buffer MUST survive in RAM!
    send_ctrl(&live, &ServerControl::Goodbye).await;
    live.close("bye").await;
    tokio::time::advance(Duration::from_millis(200)).await;
    tokio::task::yield_now().await;

    let fetcher2 = dial(&h, "operator-fetch-2").await;
    send_ctrl(
        &fetcher2,
        &ServerControl::FetchFactoryTrace {
            password: PASSWORD.into(),
            protocol_version: PROTOCOL_VERSION,
            target: UserId::new("quickshot"),
            since_wall_ms: Some(5_000),
        },
    )
    .await;
    let first = recv_ctrl(&fetcher2).await;
    assert!(matches!(
        first,
        Some(ServerControl::FactoryTraceDumpChunk { seq: 2, .. })
    ));
    assert!(matches!(
        recv_ctrl(&fetcher2).await,
        Some(ServerControl::FactoryTraceDumpEnd {
            total_chunks: 1,
            ..
        })
    ));
    fetcher2.close("done").await;

    // 5. Bad password and protocol mismatch are rejected cleanly.
    let bad_pw = dial(&h, "operator-bad-pw").await;
    send_ctrl(
        &bad_pw,
        &ServerControl::FetchFactoryTrace {
            password: "wrong".into(),
            protocol_version: PROTOCOL_VERSION,
            target: UserId::new("quickshot"),
            since_wall_ms: None,
        },
    )
    .await;
    assert_eq!(recv_ctrl(&bad_pw).await, Some(ServerControl::AuthFailed));

    let bad_ver = dial(&h, "operator-bad-ver").await;
    send_ctrl(
        &bad_ver,
        &ServerControl::FetchFactoryTrace {
            password: PASSWORD.into(),
            protocol_version: PROTOCOL_VERSION - 1,
            target: UserId::new("quickshot"),
            since_wall_ms: None,
        },
    )
    .await;
    assert_eq!(
        recv_ctrl(&bad_ver).await,
        Some(ServerControl::ProtocolMismatch {
            server_version: PROTOCOL_VERSION,
        })
    );

    // 6. Verify PeerList was never polluted by any FetchFactoryTrace connections.
    let checker = dial(&h, "checker").await;
    send_ctrl(
        &checker,
        &ServerControl::Auth {
            username: UserId::new("checker"),
            password: PASSWORD.into(),
            role: Role::Interactive,
            epoch: Epoch(0),
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await;
    assert!(matches!(
        recv_ctrl(&checker).await,
        Some(ServerControl::AuthOk { .. })
    ));
    let Some(ServerControl::PeerList { peers, .. }) = recv_ctrl(&checker).await else {
        panic!("expected PeerList");
    };
    assert!(
        peers
            .iter()
            .any(|p| { p.username == UserId::new("checker") && p.presence == Presence::Present })
    );
    assert!(
        peers
            .iter()
            .all(|p| p.username == UserId::new("checker") || p.username == UserId::new("quickshot"))
    );
}
