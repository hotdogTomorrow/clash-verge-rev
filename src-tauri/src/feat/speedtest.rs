use anyhow::{Context as _, Result};
use once_cell::sync::OnceCell;
use serde::Serialize;
use serde_yaml_ng::{Mapping, Value};
use std::net::{Ipv4Addr, TcpListener};

pub const SPEEDTEST_GROUP_PREFIX: &str = "__clash_verge_speedtest_";
// A single worker makes node tests strictly sequential and prevents multiple
// nodes from competing for the same local network capacity.
pub const SPEEDTEST_WORKER_COUNT: usize = 1;

static SPEEDTEST_WORKERS: OnceCell<Vec<SpeedTestWorker>> = OnceCell::new();

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedTestWorker {
    pub index: u8,
    pub group_name: String,
    pub port: u16,
}

pub fn speedtest_workers() -> Result<&'static [SpeedTestWorker]> {
    SPEEDTEST_WORKERS.get_or_try_init(allocate_workers).map(Vec::as_slice)
}

fn allocate_workers() -> Result<Vec<SpeedTestWorker>> {
    // Keep every socket open until all ports are selected so the OS cannot hand
    // the same ephemeral port back to another worker in this allocation pass.
    let listeners = (0..SPEEDTEST_WORKER_COUNT)
        .map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("failed to reserve a speed test worker port"))
        .collect::<Result<Vec<_>>>()?;

    listeners
        .iter()
        .enumerate()
        .map(|(index, listener)| {
            Ok(SpeedTestWorker {
                index: index as u8,
                group_name: format!("{SPEEDTEST_GROUP_PREFIX}{index}"),
                port: listener
                    .local_addr()
                    .context("failed to inspect a speed test worker port")?
                    .port(),
            })
        })
        .collect()
}

fn sequence_for<'a>(config: &'a mut Mapping, key: &str) -> Result<&'a mut Vec<Value>> {
    let key_value = Value::from(key);
    if !matches!(config.get(&key_value), Some(Value::Sequence(_))) {
        config.insert(key_value.clone(), Value::Sequence(Vec::new()));
    }

    config
        .get_mut(&key_value)
        .and_then(Value::as_sequence_mut)
        .with_context(|| format!("failed to initialize `{key}` as a sequence"))
}

fn remove_reserved_entries(items: &mut Vec<Value>) {
    items.retain(|item| {
        !item
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.starts_with(SPEEDTEST_GROUP_PREFIX))
    });
}

pub fn inject_speedtest_workers(mut config: Mapping) -> Result<Mapping> {
    let workers = speedtest_workers()?;

    let groups = sequence_for(&mut config, "proxy-groups")?;
    remove_reserved_entries(groups);
    for worker in workers {
        groups.push(Value::Mapping(serde_yaml_ng::from_str(&format!(
            r#"name: "{}"
type: select
proxies:
  - DIRECT
include-all-proxies: true
include-all-providers: true"#,
            worker.group_name
        ))?));
    }

    let listeners = sequence_for(&mut config, "listeners")?;
    remove_reserved_entries(listeners);
    for worker in workers {
        listeners.push(Value::Mapping(serde_yaml_ng::from_str(&format!(
            r#"name: "{}listener_{}"
type: mixed
listen: 127.0.0.1
port: {}
proxy: "{}"
udp: false"#,
            SPEEDTEST_GROUP_PREFIX, worker.index, worker.port, worker.group_name
        ))?));
    }

    Ok(config)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{SPEEDTEST_GROUP_PREFIX, SPEEDTEST_WORKER_COUNT, inject_speedtest_workers};
    use serde_yaml_ng::{Mapping, Value};
    use std::collections::HashSet;

    #[test]
    fn exposes_one_worker_for_sequential_node_tests() {
        assert_eq!(SPEEDTEST_WORKER_COUNT, 1);
    }

    #[test]
    fn injection_preserves_user_entries_and_replaces_reserved_entries() {
        let config: Mapping = serde_yaml_ng::from_str(
            r"proxy-groups:
  - name: user-group
    type: select
    proxies: [DIRECT]
  - name: __clash_verge_speedtest_stale
    type: select
    proxies: [DIRECT]
listeners:
  - name: user-listener
    type: mixed
    port: 23456
  - name: __clash_verge_speedtest_stale
    type: mixed
    port: 23457",
        )
        .expect("fixture should parse");

        let result = inject_speedtest_workers(config).expect("workers should inject");
        let groups = result
            .get("proxy-groups")
            .and_then(Value::as_sequence)
            .expect("proxy groups should be a sequence");
        let listeners = result
            .get("listeners")
            .and_then(Value::as_sequence)
            .expect("listeners should be a sequence");

        assert!(
            groups
                .iter()
                .any(|item| item.get("name") == Some(&Value::from("user-group")))
        );
        assert!(
            listeners
                .iter()
                .any(|item| item.get("name") == Some(&Value::from("user-listener")))
        );
        assert_eq!(
            groups
                .iter()
                .filter(|item| item
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.starts_with(SPEEDTEST_GROUP_PREFIX)))
                .count(),
            SPEEDTEST_WORKER_COUNT
        );
        assert_eq!(
            listeners
                .iter()
                .filter(|item| item
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.starts_with(SPEEDTEST_GROUP_PREFIX)))
                .count(),
            SPEEDTEST_WORKER_COUNT
        );
    }

    #[test]
    fn workers_use_unique_loopback_ports() {
        let result = inject_speedtest_workers(Mapping::new()).expect("workers should inject");
        let listeners = result
            .get("listeners")
            .and_then(Value::as_sequence)
            .expect("listeners should be a sequence");
        let ports = listeners
            .iter()
            .filter_map(|item| item.get("port").and_then(Value::as_u64))
            .collect::<HashSet<_>>();
        let names = listeners
            .iter()
            .filter_map(|item| item.get("name").and_then(Value::as_str))
            .collect::<HashSet<_>>();

        assert_eq!(ports.len(), SPEEDTEST_WORKER_COUNT);
        assert_eq!(names.len(), SPEEDTEST_WORKER_COUNT);
        assert!(
            listeners
                .iter()
                .all(|item| item.get("listen") == Some(&Value::from("127.0.0.1")))
        );
    }
}
