use securewipe::wipe::{plan_wipe, SystemCommandRunner, WipePolicy};

/// Print the plan for one device without touching it: `cargo run --example test_planner /dev/sdb`
fn main() {
    let device = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/dev/sda".to_string());
    for (policy, is_critical) in [
        (WipePolicy::Purge, false),
        (WipePolicy::Clear, false),
        (WipePolicy::Purge, true),
    ] {
        let plan = plan_wipe(
            &device,
            Some(policy),
            is_critical,
            false,
            &SystemCommandRunner,
        );
        println!("{}", serde_json::to_string_pretty(&plan).unwrap());
    }
}
