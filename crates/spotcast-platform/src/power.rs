//! Whether the computer runs on battery.

use std::fs;
use std::path::Path;

/// `Some(true)` on battery, `Some(false)` on mains power, `None` if this system cannot say.
pub fn on_battery() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        Some(on_battery_in(Path::new("/sys/class/power_supply")))
    }
    // Windows and macOS are not done yet. See issue #38.
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Reads a folder laid out like Linux `/sys/class/power_supply`. A computer with no
/// supplies at all (a desktop) is not on battery.
pub fn on_battery_in(folder: &Path) -> bool {
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    let mut discharging = false;
    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = read(&dir, "type").to_ascii_lowercase();
        if (kind == "mains" || kind.starts_with("usb")) && read(&dir, "online") == "1" {
            return false;
        }
        // Mice and headsets report scope "Device". They say nothing about the computer.
        if kind == "battery"
            && !read(&dir, "scope").eq_ignore_ascii_case("device")
            && read(&dir, "status").eq_ignore_ascii_case("discharging")
        {
            discharging = true;
        }
    }
    discharging
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Tree(std::path::PathBuf);

    impl Tree {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "spotcast-power-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Tree(path)
        }

        fn supply(&self, name: &str, files: &[(&str, &str)]) {
            let dir = self.0.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, value) in files {
                fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const DISCHARGING: [(&str, &str); 2] = [("type", "Battery"), ("status", "Discharging")];

    #[test]
    fn no_supplies_or_no_folder_is_not_battery() {
        let tree = Tree::new();
        assert!(!on_battery_in(&tree.0));
        assert!(!on_battery_in(&tree.0.join("missing")));
    }

    #[test]
    fn discharging_battery_alone_is_battery() {
        let tree = Tree::new();
        tree.supply("BAT0", &DISCHARGING);
        assert!(on_battery_in(&tree.0));
    }

    #[test]
    fn mains_online_wins_over_discharging_battery() {
        let tree = Tree::new();
        tree.supply("BAT0", &DISCHARGING);
        tree.supply("AC", &[("type", "Mains"), ("online", "1")]);
        assert!(!on_battery_in(&tree.0));
    }

    #[test]
    fn usb_power_online_is_not_battery() {
        let tree = Tree::new();
        tree.supply("BAT0", &DISCHARGING);
        tree.supply("ucsi", &[("type", "USB"), ("online", "1")]);
        assert!(!on_battery_in(&tree.0));
    }

    #[test]
    fn offline_mains_with_discharging_battery_is_battery() {
        let tree = Tree::new();
        tree.supply("BAT0", &DISCHARGING);
        tree.supply("AC", &[("type", "Mains"), ("online", "0")]);
        assert!(on_battery_in(&tree.0));
    }

    #[test]
    fn charging_or_full_battery_is_not_battery_mode() {
        let tree = Tree::new();
        tree.supply("BAT0", &[("type", "Battery"), ("status", "Charging")]);
        tree.supply("BAT1", &[("type", "Battery"), ("status", "Full")]);
        assert!(!on_battery_in(&tree.0));
    }

    #[test]
    fn device_batteries_are_ignored() {
        let tree = Tree::new();
        tree.supply(
            "hidpp_battery_0",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("status", "Discharging"),
            ],
        );
        assert!(!on_battery_in(&tree.0));
        tree.supply(
            "BAT0",
            &[
                ("type", "Battery"),
                ("scope", "System"),
                ("status", "Discharging"),
            ],
        );
        assert!(on_battery_in(&tree.0));
    }

    #[test]
    fn unreadable_supply_files_are_skipped() {
        let tree = Tree::new();
        tree.supply("odd", &[]);
        assert!(!on_battery_in(&tree.0));
    }
}
