use serde_json::json;
use zenpie_core::Health;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const PAYG: &str = "zenmux-payg";
const PAYG_KEY: &str = "sk-payg-1";
const CHAT_PATH: &str = "/v1/chat/completions";
const CHAT_BODY: &[u8] =
    br#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}],"stream":true}"#;

#[tokio::test]
async fn the_gateway_can_route_a_candidate_to_a_dedicated_pool() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY), ("team-payg", "sk-payg-team")]);
    fx.http.push(Reply::ok(b"{}".to_vec()));
    fx.inference(
        PAYG,
        json!({"pool": "team-payg"}),
        CHAT_PATH,
        &[],
        CHAT_BODY,
    )
    .await
    .expect("call");

    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer sk-payg-team")
    );
    assert_eq!(fx.health("team-payg"), vec![Health::Healthy]);
    assert_eq!(fx.health(PAYG), vec![Health::Healthy], "缺省池没被用到");
}
