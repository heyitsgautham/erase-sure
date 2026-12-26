use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

mod controller;
mod plan;
mod runner;
mod verify;

pub use plan::{plan_wipe, VerificationPlan, WipePlan};
pub use runner::{CommandOutput, CommandRunner, SystemCommandRunner, PROBE_TIMEOUT};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum WipePolicy {
    #[serde(rename = "CLEAR")]
    Clear,
    #[serde(rename = "PURGE")]
    Purge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WipeCommand {
    pub command: String,
    pub exit_code: i32,
    pub elapsed_ms: u64,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WipeResult {
    pub device: String,
    pub policy: WipePolicy,
    pub method: String, // "nvme_sanitize_block_erase", "overwrite", etc.
    pub commands: Vec<WipeCommand>,
    pub verification_samples: usize,
    pub verification_passed: bool,
    pub fallback_reason: Option<String>,
}

impl WipeResult {
    /// The NIST SP 800-88 level the method reached, which can be lower than the one asked for.
    /// A host overwrite cannot reach spare or remapped blocks, so it only counts as CLEAR.
    pub fn achieved_level(&self) -> WipePolicy {
        if self.method == "overwrite" {
            WipePolicy::Clear
        } else {
            self.policy.clone()
        }
    }
}

pub trait WipeOperations {
    fn perform_wipe(
        &self,
        device: &str,
        policy: WipePolicy,
        force_critical: bool,
    ) -> Result<WipeResult, Box<dyn std::error::Error>>;
}

/// NIST SP 800-88 aligned wipe engine.
///
/// CLEAR overwrites with zeros. PURGE uses the drive's own erase command and
/// falls back to a random overwrite. Both then sample random sectors.
pub struct NistAlignedWipe {
    runner: Box<dyn CommandRunner>,
    /// Pause between status checks of a sanitize running on the drive.
    poll_interval: Duration,
}

impl Default for NistAlignedWipe {
    fn default() -> Self {
        Self::new()
    }
}

impl NistAlignedWipe {
    /// Engine that runs the real system tools.
    pub fn new() -> Self {
        Self::with_runner(Box::new(SystemCommandRunner))
    }

    /// Engine that sends every external command through `runner`.
    pub fn with_runner(runner: Box<dyn CommandRunner>) -> Self {
        Self {
            runner,
            poll_interval: Duration::from_secs(5),
        }
    }
}

impl WipeOperations for NistAlignedWipe {
    fn perform_wipe(
        &self,
        device: &str,
        policy: WipePolicy,
        _is_critical: bool,
    ) -> Result<WipeResult, Box<dyn std::error::Error>> {
        let mut commands = Vec::new();

        info!(device, ?policy, "Starting NIST-aligned wipe");

        // Check if we have permission to write to the device
        self.check_device_permissions(device)?;

        // Step 1: Unmount all partitions on the device before wiping
        self.unmount_device(device, &mut commands)?;
        self.check_device_unused(device)?;

        let verification_samples = match policy {
            WipePolicy::Clear => 32,
            WipePolicy::Purge => 128,
        };
        let samples = self.sample_sectors(device, verification_samples)?;

        // Step 2: Erase. An `Err` here leaves the drive in an unknown state, so it must not
        // fall through to an overwrite.
        let (method, fallback_reason) = match policy {
            WipePolicy::Clear => {
                self.perform_clear_wipe(device, &mut commands)?;
                ("overwrite", None)
            }
            WipePolicy::Purge => match self.controller_erase(device, &mut commands)? {
                Ok(erase) => (erase.method(), None),
                Err(reason) => {
                    warn!(device, %reason, "No controller erase, overwriting instead");
                    self.perform_purge_wipe(device, &mut commands)?;
                    ("overwrite", Some(reason))
                }
            },
        };
        let method = method.to_string();

        // Step 3: Read the samples again, from the drive and not from the kernel's cache.
        let flush = self.probe("blockdev", &["--flushbufs", device], &mut commands)?;
        if flush.exit_code != 0 {
            return Err(format!("cannot drop cached sectors of {}", device).into());
        }
        let verification_passed = self.verify_wipe(device, &policy, &samples)?;

        info!(
            device,
            verification_samples = samples.len(),
            verification_passed,
            method = %method,
            "Wipe finished"
        );

        Ok(WipeResult {
            device: device.to_string(),
            policy,
            method,
            commands,
            verification_samples: samples.len(),
            verification_passed,
            fallback_reason,
        })
    }
}

impl NistAlignedWipe {
    fn dd_completed_ok(&self, cmd: &WipeCommand) -> bool {
        // dd returns exit code 1 when it hits end of device with no count specified
        // and reports "No space left on device". Treat this as a successful full write.
        cmd.exit_code == 0
            || (cmd.exit_code == 1
                && cmd
                    .output
                    .to_lowercase()
                    .contains("no space left on device"))
    }

    fn unmount_device(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!(device, "Unmounting all partitions");

        // Find all mounted partitions for this device
        let lsblk_result =
            self.probe("lsblk", &["-J", "-o", "NAME,MOUNTPOINT", device], commands)?;

        if lsblk_result.exit_code == 0 {
            if let Ok(lsblk_data) = serde_json::from_str::<serde_json::Value>(&lsblk_result.output)
            {
                if let Some(blockdevices) =
                    lsblk_data.get("blockdevices").and_then(|v| v.as_array())
                {
                    for device_info in blockdevices {
                        if let Some(mountpoint) =
                            device_info.get("mountpoint").and_then(|v| v.as_str())
                        {
                            if !mountpoint.is_empty() {
                                info!(device, mountpoint, "Unmounting");
                                self.probe("umount", &[mountpoint], commands)?;
                            }
                        }

                        if let Some(children) =
                            device_info.get("children").and_then(|v| v.as_array())
                        {
                            for partition in children {
                                if let Some(mountpoint) =
                                    partition.get("mountpoint").and_then(|v| v.as_str())
                                {
                                    if !mountpoint.is_empty() {
                                        info!(device, mountpoint, "Unmounting partition");
                                        self.probe("umount", &[mountpoint], commands)?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Also try to force unmount by device name patterns
        // This handles cases where the JSON parsing might fail
        for i in 1..=16 {
            let partition = format!("{}{}", device, i);
            if std::path::Path::new(&partition).exists() {
                info!(device, partition = %partition, "Force unmounting partition");
                self.probe("umount", &[&partition], commands)?;
            }
        }

        // Wait a moment for unmount to complete
        thread::sleep(Duration::from_millis(500));

        Ok(())
    }

    fn check_device_permissions(&self, device: &str) -> Result<(), Box<dyn std::error::Error>> {
        match OpenOptions::new().write(true).open(device) {
            Ok(_) => Ok(()),
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    Err(format!(
                        "Permission denied: Cannot write to device {}. \
                         This application needs elevated privileges to perform disk wiping. \
                         Please run with sudo: 'sudo securewipe wipe --device {} --danger-allow-wipe'",
                        device, device
                    )
                    .into())
                } else {
                    Err(format!("Cannot access device {}: {}", device, e).into())
                }
            }
        }
    }

    /// Refuse a device that a mount, swap, LVM, RAID or dm-crypt still holds.
    fn check_device_unused(&self, device: &str) -> Result<(), Box<dyn std::error::Error>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_EXCL on a block device fails with EBUSY while anything claims it.
            options.custom_flags(0o200);
        }
        options
            .open(device)
            .map(|_| ())
            .map_err(|e| format!("Device {} is still in use: {}", device, e).into())
    }

    fn perform_clear_wipe(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!(device, "Performing CLEAR wipe (single zero pass)");

        let of = format!("of={}", device);
        let dd_result = self.long_running(
            "dd",
            &[
                "if=/dev/zero",
                &of,
                "bs=1M",
                "conv=fdatasync",
                "status=progress",
            ],
            commands,
        )?;

        if !self.dd_completed_ok(&dd_result) {
            return Err(format!(
                "Zero-fill failed: {} (exit {})",
                dd_result.output, dd_result.exit_code
            )
            .into());
        }

        Ok(())
    }

    fn perform_purge_wipe(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!(
            device,
            "Performing PURGE wipe (HPA/DCO clear, then one random pass)"
        );

        // Step 1: Clear HPA/DCO if present
        self.clear_hpa_dco(device, commands)?;

        // Step 2: Single pass with random data
        let of = format!("of={}", device);
        let dd_result = self.long_running(
            "dd",
            &[
                "if=/dev/urandom",
                &of,
                "bs=1M",
                "conv=fdatasync",
                "status=progress",
            ],
            commands,
        )?;

        if !self.dd_completed_ok(&dd_result) {
            return Err(format!(
                "Random overwrite failed: {} (exit {})",
                dd_result.output, dd_result.exit_code
            )
            .into());
        }

        Ok(())
    }

    fn clear_hpa_dco(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!(device, "Clearing HPA/DCO settings");

        let hpa_check = self.probe("hdparm", &["-N", device], commands)?;
        if hpa_check.output.contains("HPA") {
            self.long_running("hdparm", &["-N", "p", device], commands)?;
        }

        let dco_check = self.probe("hdparm", &["--dco-identify", device], commands)?;
        if dco_check.exit_code == 0 && dco_check.output.contains("DCO") {
            self.long_running("hdparm", &["--dco-restore", device], commands)?;
        }

        Ok(())
    }

    /// Run a short read-only probe with [`PROBE_TIMEOUT`].
    fn probe(
        &self,
        command: &str,
        args: &[&str],
        commands: &mut Vec<WipeCommand>,
    ) -> Result<WipeCommand, Box<dyn std::error::Error>> {
        self.execute_command(command, args, Some(PROBE_TIMEOUT), commands)
    }

    /// Run a command that changes the device, with no timeout.
    fn long_running(
        &self,
        command: &str,
        args: &[&str],
        commands: &mut Vec<WipeCommand>,
    ) -> Result<WipeCommand, Box<dyn std::error::Error>> {
        self.execute_command(command, args, None, commands)
    }

    fn execute_command(
        &self,
        command: &str,
        args: &[&str],
        timeout: Option<Duration>,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<WipeCommand, Box<dyn std::error::Error>> {
        let start_time = Instant::now();
        let result = self.runner.run(command, args, timeout)?;

        let cmd_record = WipeCommand {
            command: format!("{} {}", command, args.join(" ")),
            exit_code: result.exit_code,
            elapsed_ms: start_time.elapsed().as_millis() as u64,
            output: result.output,
        };

        info!(
            command = %cmd_record.command,
            exit_code = cmd_record.exit_code,
            elapsed_ms = cmd_record.elapsed_ms,
            "Executed command"
        );

        commands.push(cmd_record.clone());
        Ok(cmd_record)
    }
}

#[cfg(test)]
mod tests;
