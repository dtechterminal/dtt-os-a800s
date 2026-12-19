//! `oom_score_adj` (supervisor/README.md "OOM priorities"): parsing, range, the shipped
//! values, and the allocation-free number formatting the child uses. The spawn path itself is
//! in tests/runtime.rs (`oom_score_adj_is_written_at_spawn`, Linux).

use dtt_supervisor::config::Config;

const CONF: &str = r#"
[supervisor]
socket = "/run/dtt/supervisor.sock"

[[service]]
name = "setup"
exec = ["/bin/setup"]
oneshot = true

[[service]]
name = "cardv"
exec = ["/usr/bin/cardv-wrapper"]
critical = true
"#;

#[test]
fn oom_score_adj_parses_and_defaults() {
    let c = Config::parse(CONF).unwrap();
    assert_eq!(c.supervisor.oom_score_adj, None);
    assert!(c.services.iter().all(|s| s.oom_score_adj.is_none()));
    let text = CONF
        .replace("[supervisor]\n", "[supervisor]\noom_score_adj = -1000\n")
        .replace(
            "name = \"setup\"\n",
            "name = \"setup\"\noom_score_adj = 1000\n",
        );
    let c = Config::parse(&text).unwrap();
    assert_eq!(c.supervisor.oom_score_adj, Some(-1000));
    assert_eq!(c.services[0].name, "setup");
    assert_eq!(c.services[0].oom_score_adj, Some(1000));
    assert_eq!(c.services[1].oom_score_adj, None);
}

#[test]
fn oom_score_adj_out_of_range_is_refused() {
    for bad in [
        CONF.replace(
            "name = \"setup\"\n",
            "name = \"setup\"\noom_score_adj = -1001\n",
        ),
        CONF.replace(
            "name = \"setup\"\n",
            "name = \"setup\"\noom_score_adj = 1001\n",
        ),
        CONF.replace("[supervisor]\n", "[supervisor]\noom_score_adj = -2000\n"),
    ] {
        assert!(Config::parse(&bad).is_err(), "{bad}");
    }
}

/// The supervisor and what records or keeps the board safe are never picked; the on-demand
/// and phone-only services go first; the rest keep the kernel default.
#[test]
fn shipped_oom_priorities() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../os/board/a800s/rootfs_overlay/etc/dtt/services.toml"
    ))
    .unwrap();
    let c = Config::parse(&text).unwrap();
    assert_eq!(c.supervisor.oom_score_adj, Some(-1000));
    let oom = |n: &str| {
        c.services
            .iter()
            .find(|s| s.name == n)
            .unwrap()
            .oom_score_adj
    };
    assert_eq!(oom("cardv"), Some(-1000));
    assert_eq!(oom("powerd"), Some(-1000));
    for n in ["camweb", "perfd", "updater"] {
        assert!(oom(n).is_some_and(|v| (300..=500).contains(&v)), "{n}");
    }
    assert_eq!(oom("netd"), None, "default 0");
}

#[test]
fn oom_score_adj_text_without_allocating() {
    let mut b = [0u8; 12];
    for (v, s) in [
        (0, "0"),
        (-1000, "-1000"),
        (300, "300"),
        (i32::MIN, "-2147483648"),
    ] {
        assert_eq!(dtt_supervisor::caps::decimal(v, &mut b), s.as_bytes());
    }
}
