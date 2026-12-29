mod installer;

fn parse_args(args: &[String]) -> Result<installer::CliMode, String> {
    let mut skip_panel_check = false;
    let mut check_addr: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--skip-panel-check" => skip_panel_check = true,
            "-V" | "--version" => return Ok(installer::CliMode::Version),
            "-h" | "--help" => return Ok(installer::CliMode::Help),
            "--check" => {
                let next = args
                    .get(i + 1)
                    .ok_or_else(|| "Укажите адрес колонки после --check, например --check 192.168.1.50".to_string())?;
                check_addr = Some(next.clone());
                i += 1;
            }
            arg if arg.starts_with("--check=") => {
                let val = arg.trim_start_matches("--check=").trim();
                if val.is_empty() {
                    return Err("Укажите адрес колонки после --check=, например --check=192.168.1.50".into());
                }
                check_addr = Some(val.to_string());
            }
            other => return Err(format!("Неизвестный аргумент {other:?}. См. --help.")),
        }
        i += 1;
    }
    if let Some(addr) = check_addr {
        Ok(installer::CliMode::Check(addr))
    } else {
        Ok(installer::CliMode::Serve { skip_panel_check })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().map_err(|s| format!("Некорректный аргумент {s:?}")))
        .collect::<Result<_, _>>()?;
    match parse_args(&args)? {
        installer::CliMode::Help => {
            println!("Использование: jarvis-setup [--skip-panel-check] [--check <ip[:port]>] [--version]");
            println!("  --skip-panel-check     Пропустить HTTP-проверку панели с компьютера");
            println!("  --check <ip[:port]>    Проверить колонку по ADB без запуска локального веб-сервера");
            println!("  -V, --version          Показать версию установщика и выйти");
            Ok(())
        }
        installer::CliMode::Version => {
            println!("JarvisSetup {}", installer::VERSION_STR);
            Ok(())
        }
        installer::CliMode::Check(addr) => installer::run_check_cli(&addr).await,
        installer::CliMode::Serve { skip_panel_check } => installer::run(skip_panel_check).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn cli_args_support_check_and_version_without_server() {
        assert_eq!(parse_args(&s(&[])).unwrap(), installer::CliMode::Serve { skip_panel_check: false });
        assert_eq!(parse_args(&s(&["--skip-panel-check"])).unwrap(), installer::CliMode::Serve { skip_panel_check: true });
        assert_eq!(parse_args(&s(&["--version"])).unwrap(), installer::CliMode::Version);
        assert_eq!(parse_args(&s(&["-V"])).unwrap(), installer::CliMode::Version);
        assert_eq!(parse_args(&s(&["--help"])).unwrap(), installer::CliMode::Help);
        assert_eq!(parse_args(&s(&["--check", "192.168.1.50"])).unwrap(), installer::CliMode::Check("192.168.1.50".into()));
        assert_eq!(parse_args(&s(&["--check=192.168.1.50:5556"])).unwrap(), installer::CliMode::Check("192.168.1.50:5556".into()));
        assert!(parse_args(&s(&["--check"])).is_err());
        assert!(parse_args(&s(&["--unknown"])).is_err());
    }
}
