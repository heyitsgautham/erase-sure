//! Purge through the drive's own erase commands.
//!
//! [`detect`] picks the command from what the drive reports, for both the
//! planner and the engine, so a plan never names a method the wipe will not use.

use super::*;

/// Password for the ATA security erase. The drive drops it when the erase succeeds.
/// If power fails mid-erase the drive stays locked, and this value unlocks it.
pub(super) const ATA_PASSWORD: &str = "securewipe";

/// Consecutive unreadable status replies before the outcome counts as unknown.
const MAX_STATUS_FAILURES: u32 = 12;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ControllerErase {
    NvmeBlockErase,
    NvmeCryptoErase,
    AtaBlockErase,
    AtaCryptoScramble,
    AtaSecurityEraseEnhanced,
}

/// State of a sanitize that runs in the background on the drive.
#[derive(Debug, PartialEq)]
enum SanitizeState {
    Running,
    Done,
    Failed,
}

impl ControllerErase {
    /// Name recorded in the plan and the certificate.
    pub(super) fn method(self) -> &'static str {
        match self {
            Self::NvmeBlockErase => "nvme_sanitize_block_erase",
            Self::NvmeCryptoErase => "nvme_sanitize_crypto_erase",
            Self::AtaBlockErase => "ata_sanitize_block_erase",
            Self::AtaCryptoScramble => "ata_sanitize_crypto_scramble",
            Self::AtaSecurityEraseEnhanced => "ata_security_erase_enhanced",
        }
    }
}

/// Pick the drive's strongest erase command, or say why there is none.
///
/// `probe` runs a read-only command and returns its output when it exits 0.
pub(super) fn detect(
    device: &str,
    mut probe: impl FnMut(&str, &[&str]) -> Option<String>,
) -> Result<ControllerErase, String> {
    let lsblk =
        probe("lsblk", &["-d", "-n", "-o", "TYPE,TRAN", device]).ok_or("lsblk cannot read it")?;
    let mut fields = lsblk.split_whitespace();
    // These commands erase the whole drive, so a partition must never reach them.
    if fields.next() != Some("disk") {
        return Err("not a whole disk".into());
    }
    match fields.next() {
        Some("nvme") => detect_nvme(device, probe),
        Some("sata" | "ata") => {
            let identify = probe("hdparm", &["-I", device])
                .ok_or("hdparm cannot identify it, which needs root")?;
            detect_ata(&identify)
        }
        // USB bridges often mishandle erase commands, and some lock the drive.
        other => Err(format!(
            "no controller erase over {}",
            other.unwrap_or("an unknown transport")
        )),
    }
}

fn detect_nvme(
    device: &str,
    mut probe: impl FnMut(&str, &[&str]) -> Option<String>,
) -> Result<ControllerErase, String> {
    let id_ctrl =
        probe("nvme", &["id-ctrl", device]).ok_or("nvme cannot identify it, which needs root")?;
    let sanicap = hex_field(&id_ctrl, "sanicap").unwrap_or(0);
    let erase = if sanicap & 0b10 != 0 {
        ControllerErase::NvmeBlockErase
    } else if sanicap & 0b01 != 0 {
        ControllerErase::NvmeCryptoErase
    } else {
        return Err("drive has no NVMe block or crypto sanitize".into());
    };

    // Sanitize erases every namespace on the controller, not only the one asked for.
    // --all also lists detached namespaces, and drives without namespace management reject it.
    let namespaces = probe("nvme", &["list-ns", device, "--all"])
        .or_else(|| probe("nvme", &["list-ns", device]))
        .ok_or("cannot count the drive's namespaces")?;
    match namespaces
        .lines()
        .filter(|l| l.trim_start().starts_with('['))
        .count()
    {
        1 => Ok(erase),
        n => Err(format!(
            "sanitize would erase all {} namespaces on the drive",
            n
        )),
    }
}

fn detect_ata(identify: &str) -> Result<ControllerErase, String> {
    // hdparm marks a supported and enabled feature with "*".
    let has = |name: &str| {
        identify
            .lines()
            .any(|l| l.trim_start().starts_with('*') && l.contains(name))
    };
    if has("SANITIZE feature set") {
        if has("BLOCK_ERASE_EXT") {
            return Ok(ControllerErase::AtaBlockErase);
        }
        if has("CRYPTO_SCRAMBLE_EXT") {
            return Ok(ControllerErase::AtaCryptoScramble);
        }
    }
    if !security_flag(identify, "supported: enhanced erase") {
        return Err("drive has no ATA block erase, crypto scramble or enhanced erase".into());
    }
    if security_flag(identify, "enabled") || security_flag(identify, "locked") {
        return Err("drive already has an ATA password".into());
    }
    if security_flag(identify, "frozen") {
        return Err(
            "drive security is frozen by the firmware, suspend and resume the machine and retry"
                .into(),
        );
    }
    Ok(ControllerErase::AtaSecurityEraseEnhanced)
}

/// Read one line of the `Security:` block of `hdparm -I`, where "not" marks a cleared flag.
fn security_flag(identify: &str, flag: &str) -> bool {
    identify
        .lines()
        .skip_while(|l| !l.starts_with("Security:"))
        .any(|l| l.trim() == flag)
}

/// Read a `name ... : 0x1f` line of nvme-cli output.
fn hex_field(output: &str, name: &str) -> Option<u32> {
    let line = output.lines().find(|l| l.contains(name))?;
    let value = line.rsplit(':').next()?.trim();
    u32::from_str_radix(value.trim_start_matches("0x"), 16).ok()
}

fn nvme_state(log: &str) -> Option<SanitizeState> {
    match hex_field(log, "(SSTAT)")? & 0b111 {
        1 | 4 => Some(SanitizeState::Done),
        2 => Some(SanitizeState::Running),
        3 => Some(SanitizeState::Failed),
        _ => None,
    }
}

fn ata_state(status: &str) -> Option<SanitizeState> {
    if status.contains("In Process") {
        Some(SanitizeState::Running)
    } else if status.contains("Completed Without Error") {
        Some(SanitizeState::Done)
    } else {
        // hdparm prints a failure on stderr only, so it reads as no status here and
        // stops the wipe. The drive refuses other commands in that state anyway.
        None
    }
}

impl NistAlignedWipe {
    /// Erase with the drive's own command.
    ///
    /// `Ok(Err(reason))` means the drive is idle and unlocked, so an overwrite is safe.
    /// `Err` means its state is unknown, and the caller must stop.
    pub(super) fn controller_erase(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<Result<ControllerErase, String>, Box<dyn std::error::Error>> {
        let erase = match detect(device, |program, args| {
            let result = self.probe(program, args, commands).ok()?;
            (result.exit_code == 0).then_some(result.output)
        }) {
            Ok(erase) => erase,
            Err(reason) => return Ok(Err(reason)),
        };
        info!(device, method = erase.method(), "Starting controller erase");

        let outcome = match erase {
            ControllerErase::NvmeBlockErase => self.nvme_sanitize(device, "2", commands)?,
            ControllerErase::NvmeCryptoErase => self.nvme_sanitize(device, "4", commands)?,
            ControllerErase::AtaBlockErase => {
                self.ata_sanitize(device, "--sanitize-block-erase", commands)?
            }
            ControllerErase::AtaCryptoScramble => {
                self.ata_sanitize(device, "--sanitize-crypto-scramble", commands)?
            }
            ControllerErase::AtaSecurityEraseEnhanced => {
                self.ata_security_erase(device, commands)?
            }
        };
        if outcome.is_ok() {
            // The drive changed its media behind the kernel, so drop cached sectors
            // before verification reads them.
            let flush = self.probe("blockdev", &["--flushbufs", device], commands)?;
            if flush.exit_code != 0 {
                return Err(format!("cannot drop cached sectors of {}", device).into());
            }
        }
        Ok(outcome.map(|()| erase))
    }

    fn nvme_sanitize(
        &self,
        device: &str,
        action: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<Result<(), String>, Box<dyn std::error::Error>> {
        let log = ["sanitize-log", device];
        // --ause lets a failed sanitize be cleared below. Without it the drive refuses all I/O.
        let sanact = format!("--sanact={}", action);
        let started =
            self.long_running("nvme", &["sanitize", device, &sanact, "--ause"], commands)?;
        if started.exit_code != 0 && !self.sanitize_is_running("nvme", &log, nvme_state) {
            return Ok(Err("drive rejected the sanitize command".into()));
        }
        if self.wait_for_sanitize("nvme", &log, nvme_state, commands)? == SanitizeState::Done {
            return Ok(Ok(()));
        }
        let recovered = self.long_running("nvme", &["sanitize", device, "--sanact=1"], commands)?;
        if recovered.exit_code != 0 {
            return Err(format!("sanitize failed and {} did not recover from it", device).into());
        }
        Ok(Err("drive reported that the sanitize failed".into()))
    }

    fn ata_sanitize(
        &self,
        device: &str,
        flag: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<Result<(), String>, Box<dyn std::error::Error>> {
        let args = ["--yes-i-know-what-i-am-doing", flag, device];
        let status = ["--sanitize-status", device];
        let started = self.long_running("hdparm", &args, commands)?;
        if started.exit_code != 0 && !self.sanitize_is_running("hdparm", &status, ata_state) {
            return Ok(Err("drive rejected the sanitize command".into()));
        }
        self.wait_for_sanitize("hdparm", &status, ata_state, commands)?;
        Ok(Ok(()))
    }

    /// Tell a rejected start from one that timed out after the drive began erasing.
    /// The drive also remembers its last sanitize, so an older "done" does not count.
    fn sanitize_is_running(
        &self,
        program: &str,
        args: &[&str],
        parse: fn(&str) -> Option<SanitizeState>,
    ) -> bool {
        self.probe(program, args, &mut Vec::new())
            .is_ok_and(|reply| parse(&reply.output) == Some(SanitizeState::Running))
    }

    /// Poll a background sanitize until it ends. Only the last reply is recorded.
    fn wait_for_sanitize(
        &self,
        program: &str,
        args: &[&str],
        parse: fn(&str) -> Option<SanitizeState>,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<SanitizeState, Box<dyn std::error::Error>> {
        let mut unreadable = 0;
        loop {
            let mut poll = Vec::new();
            let state = self
                .probe(program, args, &mut poll)
                .ok()
                .and_then(|reply| parse(&reply.output));
            match state {
                Some(SanitizeState::Running) => unreadable = 0,
                Some(ended) => {
                    commands.append(&mut poll);
                    return Ok(ended);
                }
                None => {
                    unreadable += 1;
                    if unreadable == MAX_STATUS_FAILURES {
                        commands.append(&mut poll);
                        return Err(
                            "a sanitize was started but the drive does not report how it \
                                    ended, so it may have failed or still be erasing"
                                .into(),
                        );
                    }
                }
            }
            thread::sleep(self.poll_interval);
        }
    }

    fn ata_security_erase(
        &self,
        device: &str,
        commands: &mut Vec<WipeCommand>,
    ) -> Result<Result<(), String>, Box<dyn std::error::Error>> {
        let run = |flag: &str, commands: &mut Vec<WipeCommand>| {
            self.long_running(
                "hdparm",
                &["--user-master", "u", flag, ATA_PASSWORD, device],
                commands,
            )
            .is_ok_and(|r| r.exit_code == 0)
        };

        warn!(
            device,
            password = ATA_PASSWORD,
            "Setting a temporary ATA password"
        );
        let erased =
            run("--security-set-pass", commands) && run("--security-erase-enhanced", commands);

        // A drive that keeps the password locks itself at the next power cycle.
        let identify = self.probe("hdparm", &["-I", device], commands)?;
        if identify.exit_code != 0
            || (security_flag(&identify.output, "enabled") && !run("--security-disable", commands))
        {
            return Err(format!(
                "{} may still be locked, unlock it with: hdparm --user-master u --security-disable {} {}",
                device, ATA_PASSWORD, device
            )
            .into());
        }
        Ok(if erased {
            Ok(())
        } else {
            Err("drive rejected the ATA security erase".into())
        })
    }
}

#[cfg(test)]
mod tests;
