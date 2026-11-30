//! R4: scheduling and cli_extras.

mod common;
use common::*;
use serde_json::json;

#[tokio::test]
async fn schedules_run_once_and_cron_catches_up_once() {
    let extras = format!("[extras]\nrun = ['{}', \"models\"]\n", fake());
    let h = H::start(&[("fj", json_provider("fj", &[], &extras))], "").await;
    let dir = tmpdir("sched").to_string_lossy().to_string();

    let (ok, v) = h.call("schedule", json!({"prompt": "scheduled hello", "cwd": dir, "provider": "fj", "at": "in 1s", "notify": false})).await;
    assert!(ok, "{v}");
    let sid = v["schedule_id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    relay::extras::tick(&h.app).await;
    let (_, list) = h.call("schedules", json!({})).await;
    let s = list.as_array().unwrap().iter().find(|s| s["schedule_id"] == sid).unwrap().clone();
    let task = s["last_task"].as_str().expect("ran").to_string();
    assert_eq!(s["enabled"], false, "one-shot is done: {s}");
    let (_, r) = h.call("task_result", json!({"task_id": task, "wait_s": 30})).await;
    assert_eq!(r["answer"], "echo: scheduled hello", "{r}");

    // cron that "was missed" while off: runs once, then moves to the next slot
    let (ok, v) = h.call("schedule", json!({"prompt": "cron job", "cwd": dir, "provider": "fj", "cron": "0 3 * * *", "notify": false})).await;
    assert!(ok, "{v}");
    let cid = v["schedule_id"].as_str().unwrap().to_string();
    h.app.db.with(|c| c.execute("UPDATE schedules SET next_run = '2020-01-01T00:00:00+00:00' WHERE id = ?1", [&cid])).unwrap();
    relay::extras::tick(&h.app).await;
    relay::extras::tick(&h.app).await;
    let (_, list) = h.call("schedules", json!({})).await;
    let s = list.as_array().unwrap().iter().find(|s| s["schedule_id"] == cid).unwrap().clone();
    assert!(s["last_task"].is_string(), "{s}");
    let next = chrono::DateTime::parse_from_rfc3339(s["next_run"].as_str().unwrap()).unwrap();
    assert!(next > chrono::Utc::now(), "next run is in the future: {s}");
    let (_, tasks) = h.call("tasks", json!({})).await;
    let n = tasks.as_array().unwrap().iter().filter(|t| t["prompt"] == "cron job").count();
    assert_eq!(n, 1, "missed slots run once, not once per slot");

    let (ok, _) = h.call("unschedule", json!({"schedule_id": cid})).await;
    assert!(ok);
    let (ok, v) = h.call("schedule", json!({"prompt": "x", "cwd": dir, "provider": "fj", "cron": "bogus"})).await;
    assert!(!ok && v.as_str().unwrap().contains("bad cron"), "{v}");
    let (ok, v) = h.call("schedule", json!({"prompt": "x", "cwd": dir, "provider": "nope", "at": "in 1m"})).await;
    assert!(!ok && v.as_str().unwrap().contains("unknown provider"), "{v}");

    let (ok, v) = h.call("cli_extras", json!({"provider": "fj"})).await;
    assert!(ok, "{v}");
    assert!(v["output"].as_str().unwrap().contains("fake/alpha-free"));
}

#[test]
fn skill_ships_and_documents_the_flow() {
    let s = relay::install::SKILL_MD;
    assert!(s.starts_with("---\nname: relay-provider"));
    for must in ["provider_save", "provider_test", "{relay_mcp_config}", "path_map", "relay_url", "[cancel]", "[check]"] {
        assert!(s.contains(must), "skill should mention {must}");
    }
}
