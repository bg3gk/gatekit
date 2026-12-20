//! Work only from a supplied log. Never echo paths, arguments or account IDs.
use super::*;
use std::{collections::BTreeSet, io::BufRead};

#[derive(Default)]
struct Group {
    pending: bool,
    launcher: usize,
    images: usize,
    dx11: usize,
    vk: usize,
    pids: BTreeSet<u32>,
    start: i64,
    game: i64,
}

fn seconds(line: &str) -> Result<i64> {
    let timestamp = line.get(1..20).ok_or("Missing Steam timestamp")?;
    let parts = timestamp
        .split(['-', ' ', ':'])
        .map(str::parse::<i64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let [year, month, day, hour, min, sec] = parts[..] else {
        return Err("Invalid Steam timestamp".into());
    };
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return Err("Invalid timestamp field".into());
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=lengths[month as usize - 1]).contains(&day) {
        return Err("Invalid date".into());
    }
    let y = year - 1;
    let days = 365 * y + y / 4 - y / 100
        + y / 400
        + lengths[..month as usize - 1].iter().sum::<i64>()
        + day;
    Ok(((days * 24 + hour) * 60 + min) * 60 + sec)
}

pub(super) fn read(input: impl BufRead) -> Result<Value> {
    let mut group = Group::default();
    let (mut closed, mut dx11, mut vk, mut launcher_only, mut dx_only, mut vk_only) =
        (0, 0, 0, 0, 0, 0);
    let (mut delays, mut multiple) = (Vec::new(), Vec::new());
    for line in input.lines() {
        let line = line?;
        if let Some((_, args)) = line.split_once("AppID 1086940 adding PID ") {
            group.pending = true;
            let words = args
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.')
                .collect::<Vec<_>>();
            let mentions = |name: &str| words.iter().any(|s| s.eq_ignore_ascii_case(name));
            if mentions("LariLauncher.exe") {
                group.launcher += 1;
                group.start = seconds(&line)?
            }
            let (dx, vk) = (mentions("bg3_dx11.exe"), mentions("bg3.exe"));
            if dx || vk {
                group.game = seconds(&line)?;
                group.pids.insert(
                    args.split_whitespace()
                        .next()
                        .ok_or("Missing tracked PID")?
                        .parse()?,
                );
                group.images += 1;
                group.dx11 += usize::from(dx);
                group.vk += usize::from(vk);
            }
        } else if group.pending && line.contains("Remove 1086940 from running list") {
            closed += 1;
            match (group.launcher, group.images) {
                (1, 1) => {
                    delays.push(group.game - group.start);
                    dx11 += group.dx11;
                    vk += group.vk;
                }
                (1, 0) => launcher_only += 1,
                (0, 1) => {
                    dx_only += group.dx11;
                    vk_only += group.vk;
                }
                _ => {}
            }
            if group.pids.len() > 1 {
                multiple.push(group.pids.len());
            }
            group = Group::default();
        }
    }
    multiple.sort_unstable();
    delays.sort_unstable();
    let n = delays.len();
    let stats = (n > 0).then(|| {
        json!({
            "min":delays[0] as f64,"max":delays[n-1] as f64,
            "median":(delays[(n-1)/2]+delays[n/2]) as f64/2.0,
            "over60":delays.iter().filter(|t| **t>60).count(),
            "over180":delays.iter().filter(|t| **t>180).count()
        })
    });
    Ok(
        json!({"appID":1086940,"closedGroups":closed,"launchersWithSingleGame":n,
        "dx11":dx11,"vulkan":vk,"secondsBetweenSteamTrackingEvents":stats,
        "oneLauncherNoGame":launcher_only,"noTrackedLauncherOneDX11":dx_only,
        "noTrackedLauncherOneVulkan":vk_only,"multipleDistinctGamePIDs":multiple,
        "incompleteTail":group.pending}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_by_removal_across_midnight() -> Result<()> {
        let log = b"[2024-02-29 23:59:57] AppID 1086940 adding PID 100 LariLauncher.exe\n\
                  [2024-03-01 00:00:05] AppID 1086940 adding PID 101 bg3.exe\n\
                  Remove 1086940 from running list\n\
                  [2024-03-01 01:01:05] AppID 1086940 adding PID 104 BG3_DX11.EXE\n\
                  [2024-03-01 01:01:06] AppID 1086940 adding PID 105 bg3.exe\n\
                  Remove 1086940 from running list\n\
                  [2024-03-01 03:03:03] AppID 1086940 adding PID 102 unrelated.exe\n";
        let result = read(&log[..])?;
        assert_eq!(result["secondsBetweenSteamTrackingEvents"]["median"], 8.0);
        assert_eq!(result["vulkan"], 1);
        assert_eq!(result["closedGroups"], 2);
        assert_eq!(result["multipleDistinctGamePIDs"], json!([2]));
        assert_eq!(result["incompleteTail"], true);
        assert!(read(io::empty())?["secondsBetweenSteamTrackingEvents"].is_null());
        Ok(())
    }
}
