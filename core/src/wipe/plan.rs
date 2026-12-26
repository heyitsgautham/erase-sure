//! Dry-run planning: what a wipe would do to a device, without touching it.

use super::{controller, CommandRunner, WipePolicy, PROBE_TIMEOUT};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WipePlan {
    pub device: String,
    pub risk: String,
    pub policy: WipePolicy,
    pub hpa_dco_clear: bool,
    pub main_method: String,
    /// Why a PURGE would overwrite instead of using the drive's own erase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub verification: VerificationPlan,
    pub blocked: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationPlan {
    pub strategy: String,
    pub samples: usize,
}

/// Plan a wipe operation without performing destructive actions.
///
/// `runner` only gets read-only probes.
pub fn plan_wipe(
    device: &str,
    policy: Option<WipePolicy>,
    is_critical: bool,
    iso_mode: bool,
    runner: &dyn CommandRunner,
) -> WipePlan {
    let policy = policy.unwrap_or(WipePolicy::Purge);
    let risk = if is_critical {
        "CRITICAL".to_string()
    } else {
        "SAFE".to_string()
    };
    let mut blocked = false;
    let mut reason = None;

    // Guard rails: block CRITICAL unless ISO mode
    if is_critical && !iso_mode {
        blocked = true;
        reason =
            Some("CRITICAL disk wipe blocked unless running from bootable ISO mode".to_string());
    }

    let probe = |program: &str, args: &[&str]| {
        let result = runner.run(program, args, Some(PROBE_TIMEOUT)).ok()?;
        (result.exit_code == 0).then_some(result.output)
    };
    let (main_method, fallback_reason) = match policy {
        WipePolicy::Clear => ("overwrite", None),
        WipePolicy::Purge => match controller::detect(device, probe) {
            Ok(erase) => (erase.method(), None),
            Err(why) => ("overwrite", Some(why)),
        },
    };
    // Only the overwrite path resets HPA/DCO.
    let hpa_dco_clear = fallback_reason.is_some()
        && probe("hdparm", &["-I", device])
            .is_some_and(|id| id.contains("HPA") || id.contains("DCO"));

    let verification = VerificationPlan {
        strategy: "random_sectors".to_string(),
        samples: 128,
    };

    WipePlan {
        device: device.to_string(),
        risk,
        policy,
        hpa_dco_clear,
        main_method: main_method.to_string(),
        fallback_reason,
        verification,
        blocked,
        reason,
    }
}
