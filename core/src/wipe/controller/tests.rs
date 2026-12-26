use super::*;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const ID_CTRL: &str = "NVME Identify Controller:\nvid       : 0x144d\nsanicap   : ";
const ONE_NAMESPACE: &str = "[   0]:0x1\n";
const LOG_RUNNING: &str = "Sanitize Progress                      (SPROG) :  32768 (50.0%)\nSanitize Status                        (SSTAT) :  0x2\n";
const LOG_DONE: &str = "Sanitize Progress                      (SPROG) :  65535\nSanitize Status                        (SSTAT) :  0x101\n";
const LOG_FAILED: &str = "Sanitize Progress                      (SPROG) :  65535\nSanitize Status                        (SSTAT) :  0x3\n";
const ATA_RUNNING: &str =
    "Sanitize status:\n    State:    SD2 Sanitize operation In Process\n    Progress: 0x7fff (50%)\n";
const ATA_DONE: &str =
    "Sanitize status:\n    State:    SD0 Sanitize Idle\n    Last Sanitize Operation Completed Without Error\n";

const FEATURES_SANITIZE: &str =
    "\t   *\tCRYPTO_SCRAMBLE_EXT command\n\t   *\tSANITIZE feature set\n";
const FEATURE_BLOCK_ERASE: &str = "\t   *\tBLOCK_ERASE_EXT command\n";

fn security(enabled: bool, frozen: bool, enhanced: bool) -> String {
    let flag = |set: bool, name: &str| format!("\t{}\t{}\n", if set { "" } else { "not" }, name);
    format!(
        "Security: \n\tMaster password revision code = 65534\n\t\tsupported\n{}{}{}{}{}\t2min for SECURITY ERASE UNIT. 2min for ENHANCED SECURITY ERASE UNIT.\n",
        flag(enabled, "enabled"),
        flag(false, "locked"),
        flag(frozen, "frozen"),
        flag(false, "expired: security count"),
        flag(enhanced, "supported: enhanced erase"),
    )
}

type Script = Vec<(String, VecDeque<(i32, String)>)>;

/// Answers each command from a script. The last answer for a command repeats.
/// A command with no script fails, as if the drive rejected it.
#[derive(Clone, Default)]
struct Drive {
    script: Arc<Mutex<Script>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl Drive {
    fn new(transport: &str) -> Self {
        Self::default()
            .on("lsblk -d", &[(0, transport)])
            .on("lsblk -J", &[(0, r#"{"blockdevices":[]}"#)])
            .on("blockdev --flushbufs", &[(0, "")])
            .on("dd ", &[(0, "")])
    }

    fn nvme(sanicap: &str) -> Self {
        Self::new("disk nvme\n")
            .on("nvme id-ctrl", &[(0, &format!("{ID_CTRL}{sanicap}\n"))])
            .on("nvme list-ns", &[(0, ONE_NAMESPACE)])
    }

    fn sata(identify: &str) -> Self {
        Self::new("disk sata\n").on("hdparm -I", &[(0, identify)])
    }

    fn on(self, prefix: &str, replies: &[(i32, &str)]) -> Self {
        let replies = replies.iter().map(|(c, o)| (*c, o.to_string())).collect();
        let mut script = self.script.lock().unwrap();
        script.retain(|(p, _)| p != prefix);
        script.push((prefix.to_string(), replies));
        drop(script);
        self
    }

    fn called(&self, prefix: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c.starts_with(prefix)).count()
    }

    /// Purge a zeroed temp file standing in for the drive.
    fn purge(&self) -> Result<WipeResult, String> {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("drive.img");
        std::fs::write(&path, vec![0u8; 64 * 1024]).unwrap();
        let mut engine = NistAlignedWipe::with_runner(Box::new(self.clone()));
        engine.poll_interval = Duration::ZERO;
        engine
            .perform_wipe(path.to_str().unwrap(), WipePolicy::Purge, false)
            .map_err(|e| e.to_string())
    }

    fn plan(&self, policy: WipePolicy) -> WipePlan {
        plan_wipe("/dev/fake", Some(policy), false, false, self)
    }
}

impl CommandRunner for Drive {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        _timeout: Option<Duration>,
    ) -> Result<CommandOutput, Box<dyn std::error::Error>> {
        let call = format!("{} {}", program, args.join(" "));
        self.calls.lock().unwrap().push(call.clone());
        let mut script = self.script.lock().unwrap();
        let (exit_code, output) = script
            .iter_mut()
            .filter(|(prefix, _)| call.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, replies)| {
                if replies.len() > 1 {
                    replies.pop_front().unwrap()
                } else {
                    replies[0].clone()
                }
            })
            .unwrap_or((1, String::new()));
        Ok(CommandOutput { exit_code, output })
    }
}

#[test]
fn nvme_block_erase_waits_until_the_drive_is_done() {
    let drive = Drive::nvme("0x3").on("nvme sanitize ", &[(0, "")]).on(
        "nvme sanitize-log",
        &[(0, LOG_RUNNING), (0, LOG_RUNNING), (0, LOG_DONE)],
    );
    let result = drive.purge().unwrap();

    assert_eq!(result.method, "nvme_sanitize_block_erase");
    assert!(result.fallback_reason.is_none());
    assert!(result.verification_passed);
    assert_eq!(drive.called("nvme sanitize-log"), 3);
    assert_eq!(drive.called("dd "), 0);

    let recorded: Vec<_> = result.commands.iter().map(|c| c.command.as_str()).collect();
    let start = recorded
        .iter()
        .find(|c| c.starts_with("nvme sanitize "))
        .unwrap();
    assert!(start.ends_with("--sanact=2 --ause"), "{}", start);
    let polls = recorded
        .iter()
        .filter(|c| c.contains("sanitize-log"))
        .count();
    assert_eq!(polls, 1, "only the final status belongs in the certificate");
}

#[test]
fn nvme_uses_crypto_erase_when_block_erase_is_missing() {
    let drive = Drive::nvme("0x1")
        .on("nvme sanitize ", &[(0, "")])
        .on("nvme sanitize-log", &[(0, LOG_DONE)]);
    let result = drive.purge().unwrap();

    assert_eq!(result.method, "nvme_sanitize_crypto_erase");
    assert!(result
        .commands
        .iter()
        .any(|c| c.command.contains("--sanact=4")));
}

#[test]
fn nvme_with_several_namespaces_is_never_sanitized() {
    let drive = Drive::nvme("0x3").on("nvme list-ns", &[(0, "[   0]:0x1\n[   1]:0x2\n")]);
    let result = drive.purge().unwrap();

    assert_eq!(result.method, "overwrite");
    assert!(result.fallback_reason.unwrap().contains("all 2 namespaces"));
    assert_eq!(drive.called("nvme sanitize"), 0);
}

#[test]
fn rejected_sanitize_ignores_an_older_success_and_overwrites() {
    let nvme = Drive::nvme("0x3").on("nvme sanitize-log", &[(0, LOG_DONE)]);
    assert_eq!(nvme.purge().unwrap().method, "overwrite");
    assert_eq!(nvme.called("dd if=/dev/urandom"), 1);

    let sata = Drive::sata(&format!("{FEATURE_BLOCK_ERASE}{FEATURES_SANITIZE}"))
        .on("hdparm --sanitize-status", &[(0, ATA_DONE)]);
    assert_eq!(sata.purge().unwrap().method, "overwrite");
}

#[test]
fn a_start_that_errors_after_the_erase_began_is_still_waited_for() {
    let drive = Drive::nvme("0x3").on("nvme sanitize-log", &[(0, LOG_RUNNING), (0, LOG_DONE)]);
    let result = drive.purge().unwrap();

    assert_eq!(result.method, "nvme_sanitize_block_erase");
    assert_eq!(drive.called("dd "), 0);
}

#[test]
fn failed_nvme_sanitize_overwrites_only_after_the_drive_recovers() {
    let failed = Drive::nvme("0x3")
        .on("nvme sanitize ", &[(0, "")])
        .on("nvme sanitize-log", &[(0, LOG_FAILED)]);
    let result = failed.purge().unwrap();
    assert_eq!(result.method, "overwrite");
    assert!(result.fallback_reason.unwrap().contains("sanitize failed"));

    let stuck = failed.on("nvme sanitize ", &[(0, ""), (1, "")]);
    stuck.calls.lock().unwrap().clear();
    assert!(stuck.purge().unwrap_err().contains("did not recover"));
    assert_eq!(stuck.called("dd "), 0);
}

#[test]
fn unreadable_status_stops_the_wipe_instead_of_overwriting() {
    let drive = Drive::nvme("0x3").on("nvme sanitize ", &[(0, "")]);

    assert!(drive.purge().unwrap_err().contains("still be erasing"));
    assert_eq!(drive.called("dd "), 0);
}

#[test]
fn sata_drive_is_sanitized_with_its_strongest_command() {
    let block = Drive::sata(&format!("{FEATURE_BLOCK_ERASE}{FEATURES_SANITIZE}"))
        .on(
            "hdparm --yes-i-know-what-i-am-doing --sanitize-block-erase",
            &[(0, "Operation started in background\n")],
        )
        .on(
            "hdparm --sanitize-status",
            &[(0, ATA_RUNNING), (0, ATA_DONE)],
        );
    let result = block.purge().unwrap();
    assert_eq!(result.method, "ata_sanitize_block_erase");
    assert_eq!(block.called("hdparm --sanitize-status"), 2);
    assert_eq!(block.called("dd "), 0);

    let crypto = Drive::sata(FEATURES_SANITIZE);
    assert_eq!(
        crypto.plan(WipePolicy::Purge).main_method,
        "ata_sanitize_crypto_scramble"
    );
}

#[test]
fn failed_ata_sanitize_stops_the_wipe() {
    let drive = Drive::sata(&format!("{FEATURE_BLOCK_ERASE}{FEATURES_SANITIZE}"))
        .on("hdparm --yes-i-know-what-i-am-doing", &[(0, "")])
        .on(
            "hdparm --sanitize-status",
            &[(5, "Issuing SANITIZE_STATUS command\n")],
        );

    assert!(drive.purge().unwrap_err().contains("may have failed"));
    assert_eq!(drive.called("dd "), 0);
}

#[test]
fn ata_security_erase_is_used_without_sanitize_support() {
    let drive = Drive::sata(&security(false, false, true)).on("hdparm --user-master u", &[(0, "")]);
    let result = drive.purge().unwrap();

    assert_eq!(result.method, "ata_security_erase_enhanced");
    assert_eq!(drive.called("hdparm --user-master u --security-disable"), 0);
    assert_eq!(drive.called("dd "), 0);
}

#[test]
fn failed_ata_security_erase_removes_the_password_first() {
    let ready = security(false, false, true);
    let locked = security(true, false, true);
    let drive = Drive::sata("")
        .on("hdparm -I", &[(0, &ready), (0, &locked)])
        .on("hdparm --user-master u --security-set-pass", &[(0, "")])
        .on("hdparm --user-master u --security-disable", &[(0, "")]);
    let result = drive.purge().unwrap();
    assert_eq!(result.method, "overwrite");
    assert_eq!(drive.called("hdparm --user-master u --security-disable"), 1);

    let stuck = Drive::sata("")
        .on("hdparm -I", &[(0, &ready), (0, &locked)])
        .on("hdparm --user-master u --security-set-pass", &[(0, "")]);
    let err = stuck.purge().unwrap_err();
    assert!(err.contains("may still be locked"), "{}", err);
    assert!(err.contains(ATA_PASSWORD), "{}", err);
    assert_eq!(stuck.called("dd "), 0);
}

#[test]
fn drives_that_must_not_get_a_controller_erase_say_why() {
    let sanitize = format!("{FEATURE_BLOCK_ERASE}{FEATURES_SANITIZE}");
    let ata = |identify: &str| Drive::sata(identify);
    for (drive, why) in [
        (Drive::new("part\n"), "not a whole disk"),
        (Drive::new("loop\n"), "not a whole disk"),
        (Drive::new(""), "not a whole disk"),
        (Drive::new("disk usb\n"), "over usb"),
        (Drive::new("disk\n"), "unknown transport"),
        (Drive::nvme("0"), "no NVMe block or crypto"),
        (Drive::nvme("0x4"), "no NVMe block or crypto"),
        (ata(&security(false, true, true)), "frozen"),
        (ata(&security(true, false, true)), "already has"),
        (ata(&security(false, false, false)), "no ATA"),
        (ata(&sanitize.replace('*', " ")), "no ATA"),
    ] {
        let plan = drive.plan(WipePolicy::Purge);
        assert_eq!(plan.main_method, "overwrite");
        let reason = plan.fallback_reason.unwrap();
        assert!(reason.contains(why), "{} should mention {}", reason, why);
    }
}

#[test]
fn clear_never_uses_the_drives_own_erase() {
    let drive = Drive::nvme("0x3");
    let plan = drive.plan(WipePolicy::Clear);

    assert_eq!(plan.main_method, "overwrite");
    assert!(plan.fallback_reason.is_none());
    assert_eq!(drive.called("nvme"), 0);
}
