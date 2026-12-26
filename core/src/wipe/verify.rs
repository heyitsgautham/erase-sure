//! Post-wipe verification: read random sectors before the wipe, then prove they are gone.

use super::*;

const SECTOR: usize = 512;

/// Candidates read per wanted sample while looking for sectors that hold data.
const CANDIDATES_PER_SAMPLE: usize = 8;

/// One sector as it was before the wipe.
pub(super) struct Sample {
    offset: u64,
    before: [u8; SECTOR],
}

/// Zeros, or the all-ones pattern that erased flash can read back as.
fn is_blank(sector: &[u8; SECTOR]) -> bool {
    matches!(sector[0], 0x00 | 0xFF) && sector.iter().all(|b| *b == sector[0])
}

/// Whether `after` proves the sector was wiped.
/// How random it looks says nothing, because ordinary and encrypted data look random too.
fn is_wiped(policy: &WipePolicy, before: &[u8; SECTOR], after: &[u8; SECTOR]) -> bool {
    match policy {
        WipePolicy::Clear => after.iter().all(|b| *b == 0),
        WipePolicy::Purge => is_blank(after) || after != before,
    }
}

impl NistAlignedWipe {
    /// Read `count` random sectors before the wipe.
    ///
    /// Sectors that already hold data come first, since a blank one proves nothing later.
    /// Unreadable sectors are skipped, so a failing drive can still be wiped.
    pub(super) fn sample_sectors(
        &self,
        device: &str,
        count: usize,
    ) -> Result<Vec<Sample>, Box<dyn std::error::Error>> {
        let mut file = OpenOptions::new().read(true).open(device)?;
        let device_size = file.seek(SeekFrom::End(0))?;
        let sector_count = device_size / SECTOR as u64;
        if sector_count == 0 {
            return Err(format!(
                "Cannot verify {}: size {} bytes holds no full 512-byte sector",
                device, device_size
            )
            .into());
        }

        let mut rng = rand::thread_rng();
        let mut samples = Vec::with_capacity(count);
        let mut blank = Vec::new();
        for _ in 0..count * CANDIDATES_PER_SAMPLE {
            if samples.len() == count {
                break;
            }
            let offset = (rng.next_u64() % sector_count) * SECTOR as u64;
            let mut before = [0u8; SECTOR];
            file.seek(SeekFrom::Start(offset))?;
            if file.read_exact(&mut before).is_err() {
                continue;
            }
            let sample = Sample { offset, before };
            if is_blank(&sample.before) {
                blank.push(sample);
            } else {
                samples.push(sample);
            }
        }
        info!(
            device,
            with_data = samples.len(),
            "Sampled sectors before the wipe"
        );
        blank.truncate(count - samples.len());
        samples.append(&mut blank);
        Ok(samples)
    }

    /// Read the sampled sectors again. One that kept its data fails the whole wipe.
    pub(super) fn verify_wipe(
        &self,
        device: &str,
        policy: &WipePolicy,
        samples: &[Sample],
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let mut file = OpenOptions::new().read(true).open(device)?;
        let mut wiped = 0;
        for sample in samples {
            let mut after = [0u8; SECTOR];
            file.seek(SeekFrom::Start(sample.offset))?;
            file.read_exact(&mut after)?;
            if is_wiped(policy, &sample.before, &after) {
                wiped += 1;
            }
        }
        let passed = !samples.is_empty() && wiped == samples.len();

        info!(
            device,
            wiped,
            sample_count = samples.len(),
            passed,
            "Verification sampling complete"
        );
        Ok(passed)
    }
}

#[cfg(test)]
mod tests;
