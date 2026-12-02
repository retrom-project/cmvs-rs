//! Generic engine-profile resolution for CMVS/CVNS directories.
//!
//! Uses upstream's built-in `Registry` first. When an explicit profile is not supplied
//! and the game is unlisted or partially patched (e.g., localized scripts or one patched
//! executable), falls back purely via binary structure:
//! 1. Any untouched known engine executable (`cmvs64.exe`/`cmvs32.exe`/`cmvs.exe`/`cvns.exe`).
//! 2. Generic container headers (`PSS0`/`PS2A`, `CPZ1`..`CPZ7`) and the standard Windows
//!    PE COFF `TimeDateStamp` header to select the closest engine build date.
use cmvs_core::{
    format::digest::sha256_reader,
    host::filesystem::HostFs,
    profile::{EXECUTABLE_NAMES, Family, GameFiles, Registry, SelectionError},
};
use cmvs_host::{EncodingPolicy, GameBootstrap};
use std::{collections::BTreeSet, error::Error, io::Read, path::Path, sync::Arc};

const PE_HEADER_PROBE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CpzFamily {
    Cpz1,
    Cpz2,
    Cpz3,
    Cpz5,
    Cpz6,
    Cpz7,
}

/// Resolves a game bootstrap using explicit profile override, built-in registry matching,
/// or generic binary-header inference for patched/unlisted builds.
pub fn resolve_bootstrap(
    fs: Arc<dyn HostFs>,
    root: &Path,
    explicit_profile: Option<&str>,
    encoding_policy: EncodingPolicy,
) -> Result<GameBootstrap, Box<dyn Error + Send + Sync>> {
    let explicit = explicit_profile
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"));
    if let Some(profile) = explicit {
        return GameBootstrap::load(fs, root, Some(profile), encoding_policy);
    }

    match GameBootstrap::load(Arc::clone(&fs), root, None, encoding_policy) {
        Ok(bootstrap) => Ok(bootstrap),
        Err(error) => {
            let needs_fallback = error
                .downcast_ref::<SelectionError>()
                .is_some_and(|err| {
                    matches!(
                        err,
                        SelectionError::UnknownGame(_) | SelectionError::UnknownBinary { .. }
                    )
                });
            if !needs_fallback {
                return Err(error);
            }
            let inferred = infer_profile(&*fs, root)?;
            GameBootstrap::load(fs, root, Some(&inferred), encoding_policy)
        }
    }
}

/// Returns all built-in engine profile IDs sorted chronologically/lexicographically.
pub fn builtin_profile_ids() -> Vec<String> {
    Registry::builtin()
        .profiles()
        .iter()
        .map(|profile| profile.id.clone())
        .collect()
}

fn infer_profile(fs: &dyn HostFs, root: &Path) -> Result<String, Box<dyn Error + Send + Sync>> {
    let registry = Registry::builtin();
    let files = GameFiles::discover_with_fs(fs, root)?;

    // 1. If at least one standard executable is untouched and matches a single engine profile,
    // prefer it over patched sibling executables (e.g., localized cmvs32.exe alongside stock cmvs64.exe).
    let mut matched_profiles = BTreeSet::new();
    for exe_name in EXECUTABLE_NAMES {
        let exe_path = root.join(exe_name);
        if !fs.is_file(&exe_path) {
            continue;
        }
        if let Ok(file) = fs.open_read(&exe_path)
            && let Ok(digest) = sha256_reader(file)
            && let Some((profile, _)) = registry.binary(&digest)
        {
            matched_profiles.insert(profile.id.as_str());
        }
    }
    if matched_profiles.len() == 1 {
        return Ok((*matched_profiles.iter().next().expect("checked len == 1")).to_owned());
    }

    // 2. Pure generic binary header inspection: script/archive magic + Windows PE COFF TimeDateStamp.
    let cpz_version = read_magic4(fs, &root.join(&files.script_archive)).and_then(|magic| {
        match &magic {
            b"CPZ1" => Some(CpzFamily::Cpz1),
            b"CPZ2" => Some(CpzFamily::Cpz2),
            b"CPZ3" => Some(CpzFamily::Cpz3),
            b"CPZ5" => Some(CpzFamily::Cpz5),
            b"CPZ6" => Some(CpzFamily::Cpz6),
            b"CPZ7" => Some(CpzFamily::Cpz7),
            _ => None,
        }
    });
    let start_magic = read_magic4(fs, &root.join(&files.start_script));
    let is_cvns = start_magic.as_ref().is_some_and(|m| m == b"PSS0")
        || matches!(cpz_version, Some(CpzFamily::Cpz1 | CpzFamily::Cpz2))
        || files
            .start_script
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".pss");
    let family = if is_cvns { Family::Cvns } else { Family::Cmvs };

    let pe_date = probe_pe_build_date(fs, root);
    select_profile_by_format_and_date(registry, family, cpz_version, pe_date)
        .ok_or_else(|| "unable to infer CMVS/CVNS engine profile from game headers".into())
}

fn select_profile_by_format_and_date(
    registry: &Registry,
    family: Family,
    cpz: Option<CpzFamily>,
    pe_date: Option<u32>,
) -> Option<String> {
    let mut candidates: Vec<(u32, &str)> = registry
        .profiles()
        .iter()
        .filter(|profile| profile.family == family)
        .filter_map(|profile| parse_profile_date(&profile.id).map(|date| (date, profile.id.as_str())))
        .collect();
    candidates.sort_by_key(|&(date, _)| date);
    if candidates.is_empty() {
        return None;
    }

    // Narrow to container-compatible date range when CPZ magic is recognized.
    let container_range: Option<(u32, u32)> = match (family, cpz) {
        (Family::Cvns, Some(CpzFamily::Cpz1)) => Some((20040101, 20051231)),
        (Family::Cvns, Some(CpzFamily::Cpz2)) => Some((20050101, 20991231)),
        (Family::Cmvs, Some(CpzFamily::Cpz3)) => Some((20070101, 20101231)),
        (Family::Cmvs, Some(CpzFamily::Cpz5)) => Some((20110101, 20151231)),
        (Family::Cmvs, Some(CpzFamily::Cpz6)) => Some((20160101, 20161231)),
        (Family::Cmvs, Some(CpzFamily::Cpz7)) => Some((20170101, 20991231)),
        _ => None,
    };
    let scoped: Vec<(u32, &str)> = if let Some((lo, hi)) = container_range {
        let filtered: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|&(date, _)| (lo..=hi).contains(&date))
            .collect();
        if filtered.is_empty() {
            candidates
        } else {
            filtered
        }
    } else {
        candidates
    };

    if let Some(target_date) = pe_date {
        // Prefer the latest engine build profile on or before the executable's PE timestamp.
        if let Some(&(_, id)) = scoped.iter().rev().find(|&&(date, _)| date <= target_date) {
            return Some(id.to_owned());
        }
        return Some(scoped[0].1.to_owned());
    }

    // Without a PE timestamp, pick the newest profile in the container-compatible family range.
    scoped.last().map(|&(_, id)| id.to_owned())
}

fn parse_profile_date(id: &str) -> Option<u32> {
    let suffix = id.rsplit_once('-')?.1;
    if suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_digit()) {
        suffix.parse().ok()
    } else {
        None
    }
}

fn read_magic4(fs: &dyn HostFs, path: &Path) -> Option<[u8; 4]> {
    let mut file = fs.open_read(path).ok()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).ok()?;
    Some(magic)
}

fn probe_pe_build_date(fs: &dyn HostFs, root: &Path) -> Option<u32> {
    // Prefer 64-bit / standard executable headers; read only the first 4 KiB.
    for exe_name in ["cmvs64.exe", "cmvs32.exe", "cmvs.exe", "cvns.exe"] {
        let exe_path = root.join(exe_name);
        if !fs.is_file(&exe_path) {
            continue;
        }
        let Ok(file) = fs.open_read(&exe_path) else {
            continue;
        };
        let mut header = Vec::new();
        if file
            .take(PE_HEADER_PROBE_BYTES as u64)
            .read_to_end(&mut header)
            .is_err()
        {
            continue;
        }
        if let Some(timestamp) = parse_pe_timestamp(&header)
            && let Some(date) = unix_timestamp_to_yyyymmdd(timestamp)
            && (20030101..=20351231).contains(&date)
        {
            return Some(date);
        }
    }
    None
}

pub(crate) fn parse_pe_timestamp(header: &[u8]) -> Option<u32> {
    if header.len() < 0x40 || &header[0..2] != b"MZ" {
        return None;
    }
    let pe_offset = u32::from_le_bytes(header[0x3c..0x40].try_into().ok()?) as usize;
    let coff_end = pe_offset.checked_add(12)?;
    if coff_end > header.len() || &header[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return None;
    }
    let ts = u32::from_le_bytes(header[pe_offset + 8..pe_offset + 12].try_into().ok()?);
    (ts > 0).then_some(ts)
}

/// Converts a Unix UTC timestamp (seconds since 1970-01-01) into `YYYYMMDD`.
pub(crate) fn unix_timestamp_to_yyyymmdd(seconds: u32) -> Option<u32> {
    // Howard Hinnant's civil-from-days algorithm (UTC, Gregorian proleptic calendar).
    let days = i64::from(seconds / 86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(year as u32 * 10_000 + m as u32 * 100 + d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pe_unix_timestamps_to_yyyymmdd() {
        assert_eq!(unix_timestamp_to_yyyymmdd(1_195_303_138), Some(20071117));
        assert_eq!(unix_timestamp_to_yyyymmdd(1_306_338_095), Some(20110525));
        assert_eq!(unix_timestamp_to_yyyymmdd(1_434_882_985), Some(20150621));
        assert_eq!(unix_timestamp_to_yyyymmdd(1_454_300_528), Some(20160201));
        assert_eq!(unix_timestamp_to_yyyymmdd(1_511_938_930), Some(20171129));
    }

    #[test]
    fn parses_valid_pe_coff_timestamp_and_rejects_corrupt_headers() {
        let mut pe = vec![0u8; 0x100];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x88..0x8c].copy_from_slice(&1_434_882_985u32.to_le_bytes());
        assert_eq!(parse_pe_timestamp(&pe), Some(1_434_882_985));

        assert_eq!(parse_pe_timestamp(b"not a pe"), None);
    }

    #[test]
    fn infers_engine_profiles_from_format_and_pe_date() {
        let reg = Registry::builtin();
        assert_eq!(
            select_profile_by_format_and_date(
                reg,
                Family::Cmvs,
                Some(CpzFamily::Cpz3),
                Some(20071117)
            )
            .as_deref(),
            Some("cmvs-20071117")
        );
        assert_eq!(
            select_profile_by_format_and_date(
                reg,
                Family::Cmvs,
                Some(CpzFamily::Cpz5),
                Some(20150621)
            )
            .as_deref(),
            Some("cmvs-20150405")
        );
        assert_eq!(
            select_profile_by_format_and_date(
                reg,
                Family::Cmvs,
                Some(CpzFamily::Cpz6),
                Some(20160201)
            )
            .as_deref(),
            Some("cmvs-20160201")
        );
        assert_eq!(
            select_profile_by_format_and_date(
                reg,
                Family::Cmvs,
                Some(CpzFamily::Cpz7),
                Some(20171129)
            )
            .as_deref(),
            Some("cmvs-20171129")
        );
        assert_eq!(
            select_profile_by_format_and_date(
                reg,
                Family::Cvns,
                Some(CpzFamily::Cpz2),
                Some(20090203)
            )
            .as_deref(),
            Some("cvns-20090203")
        );
        // Header-only fallback without PE executable:
        assert_eq!(
            select_profile_by_format_and_date(reg, Family::Cmvs, Some(CpzFamily::Cpz7), None)
                .as_deref(),
            Some("cmvs-20221105")
        );
        assert_eq!(
            select_profile_by_format_and_date(reg, Family::Cvns, Some(CpzFamily::Cpz2), None)
                .as_deref(),
            Some("cvns-20090203")
        );
    }
}
