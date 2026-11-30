use anyhow::{Context, Result};
use serde_json::json;
use std::fs;

pub fn run(limit: usize, machine: bool) -> Result<()> {
    let data = fs::read_to_string("/var/lib/dpkg/status")?;
    render(&data, limit, machine)
}

fn report(data: &str, limit: usize) -> Result<serde_json::Value> {
    let mut packages = Vec::new();
    let mut total = 0u64;
    for record in data.split("\n\n") {
        let mut name = "";
        let mut installed = false;
        let mut size = "0";
        let mut essential = false;
        let mut priority = "";
        let mut depends = String::new();
        let mut continuation = false;
        for line in record.lines() {
            if line.starts_with([' ', '\t']) {
                if continuation {
                    depends.push(' ');
                    depends.push_str(line.trim());
                }
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            continuation = key == "Depends";
            match key {
                "Package" => name = value,
                "Status" => installed = value == "install ok installed",
                "Installed-Size" => size = value,
                "Essential" => essential = value == "yes",
                "Priority" => priority = value,
                "Depends" => depends.push_str(value),
                _ => (),
            }
        }
        if installed {
            let size = size
                .parse::<u64>()
                .ok()
                .and_then(|kib| kib.checked_mul(1024))
                .with_context(|| format!("Invalid Installed-Size for package {name}"))?;
            total = total
                .checked_add(size)
                .context("Installed footprint overflow")?;
            packages.push((
                std::cmp::Reverse(size),
                name,
                essential,
                priority,
                depends.split(',').filter(|s| !s.trim().is_empty()).count(),
            ));
        }
    }
    packages.sort_unstable();
    if limit > 0 {
        packages.truncate(limit);
    }
    let rows:Vec<_>=packages.into_iter().map(|(size,name,essential,priority,count)|json!({"package":name,"installed_bytes":size.0,"essential":essential,"priority":priority,"depends_count":count})).collect();
    Ok(
        json!({"schema_version":1,"timestamp":chonk_lib::utc_now()?,"total_installed_bytes":total,"packages":rows}),
    )
}

fn render(data: &str, limit: usize, machine: bool) -> Result<()> {
    let value = report(data, limit)?;
    if machine {
        println!("{value}");
    } else {
        let mut rows = vec![(
            "Package".into(),
            format!(
                "{:>12}  {:9}  {:10}  Depends",
                "Bytes", "Essential", "Priority"
            ),
        )];
        for row in value["packages"].as_array().unwrap() {
            let essential = if row["essential"] == true {
                "true"
            } else {
                "false"
            };
            rows.push((
                row["package"].as_str().unwrap().into(),
                format!(
                    "{:>12}  {essential:9}  {:10}  {}",
                    row["installed_bytes"].as_u64().unwrap(),
                    row["priority"].as_str().unwrap(),
                    row["depends_count"]
                ),
            ));
        }
        chonk_lib::table(&rows);
        println!("Total installed: {} bytes", value["total_installed_bytes"]);
    }
    Ok(())
}

#[test]
fn package_weight_counts_installed_architectures_and_dependency_groups() -> Result<()> {
    let status="Package: sample\nArchitecture: i386\nStatus: install ok installed\nInstalled-Size: 2\n\nPackage: removed\nStatus: deinstall ok config-files\nInstalled-Size: invalid\n\nPackage: sample\nArchitecture: amd64\nStatus: install ok installed\nInstalled-Size: 8\nEssential: yes\nPriority: required\nDepends: libc6 (>= 2),\n helper | alternative\n";
    let mut value = report(status, 0)?;
    value.as_object_mut().unwrap().remove("timestamp").unwrap();
    assert_eq!(
        value,
        json!({"schema_version":1,"total_installed_bytes":10240,"packages":[
            {"package":"sample","installed_bytes":8192,"essential":true,"priority":"required","depends_count":2},
            {"package":"sample","installed_bytes":2048,"essential":false,"priority":"","depends_count":0}
        ]})
    );
    let limited = report(status, 1)?;
    assert_eq!(limited["packages"], json!([value["packages"][0]]));
    assert_eq!(limited["total_installed_bytes"], 10240);
    let bad = "Package: broken\nInstalled-Size: invalid\nStatus: install ok installed\n";
    assert!(report(bad, 0)
        .unwrap_err()
        .to_string()
        .contains("package broken"));
    Ok(())
}
