//! Background checks use the OS scheduler so browser commands stay offline.

use super::absolute_env;
use hrafn_proto::install::{InstallLayout, replace};
use std::process::Command;

fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .map_err(|e| format!("start {program}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(format!("{program} failed ({}): {message}", output.status))
}

#[cfg(target_os = "linux")]
const TIMER: &str = "[Unit]\nDescription=Check Hrafn main for updates\n\
                     [Timer]\nOnActiveSec=1min\nOnUnitActiveSec=15min\n\
                     [Install]\nWantedBy=timers.target\n";

#[cfg(target_os = "linux")]
pub(super) fn enable(layout: &InstallLayout) -> Result<(), String> {
    use std::path::PathBuf;

    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(absolute_env("HOME")?.join(".config"));
    let units = config.join("systemd/user");
    let executable = layout
        .package
        .cli
        .to_str()
        .ok_or("systemd unit path must be UTF-8")?;
    let unit = linux_service(executable);
    replace(&units.join("hrafn-update.service"), unit.as_bytes(), false)?;
    replace(&units.join("hrafn-update.timer"), TIMER.as_bytes(), false)?;
    run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
    run(Command::new("systemctl").args(["--user", "enable", "--now", "hrafn-update.timer"]))
        .map_err(|e| {
            format!("{e}. Use `hrafn update now` on systems without a systemd user manager")
        })
}

#[cfg(target_os = "linux")]
fn linux_service(executable: &str) -> String {
    let executable = executable
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!(
        "[Unit]\nDescription=Install available Hrafn update\n\
             [Service]\nType=oneshot\nExecStart=:/usr/bin/env -- \"{executable}\" update _scheduled\n"
    )
}

#[cfg(target_os = "linux")]
pub(super) fn disable() -> Result<(), String> {
    run(Command::new("systemctl").args(["--user", "disable", "--now", "hrafn-update.timer"]))
}

#[cfg(target_os = "linux")]
pub(super) fn is_registered() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", "hrafn-update.timer"])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(any(windows, test))]
const WORKER: &str = r#"
$ErrorActionPreference = 'Stop'
$install = Join-Path $env:LOCALAPPDATA 'Programs\hrafn'
$cli = Join-Path $install 'hrafn.exe'
if (!(Test-Path -LiteralPath $cli)) {
    $cli += '.hrafn-prev'
}
$work = Join-Path $install ('updates\worker-' + [Guid]::NewGuid().ToString('N'))
$worker = Join-Path $work 'hrafn.exe'
New-Item -ItemType Directory -Path $work | Out-Null
try {
    Copy-Item -LiteralPath $cli -Destination $worker
    & $worker update _scheduled
    $code = $LASTEXITCODE
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
exit $code
"#;

#[cfg(windows)]
fn task_name() -> Result<String, String> {
    let sid =
        crate::windows::current_user_sid().map_err(|e| format!("get Windows user SID: {e}"))?;
    Ok(format!("Hrafn Update {sid}"))
}

#[cfg(windows)]
fn schtasks() -> Result<Command, String> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let executable = absolute_env("SystemRoot")?.join(r"System32\schtasks.exe");
    let mut cmd = Command::new(executable);
    cmd.creation_flags(CREATE_NO_WINDOW);
    Ok(cmd)
}

#[cfg(windows)]
pub(super) fn enable(layout: &InstallLayout) -> Result<(), String> {
    let sid =
        crate::windows::current_user_sid().map_err(|e| format!("get Windows user SID: {e}"))?;
    let powershell =
        absolute_env("SystemRoot")?.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let xml = task_xml(&sid, &powershell.to_string_lossy());
    let xml_path = layout.state.join("task.xml");
    replace(&xml_path, &xml, false)?;
    run(schtasks()?
        .args(["/Create", "/TN", &task_name()?, "/XML"])
        .arg(xml_path)
        .arg("/F"))
}

#[cfg(any(windows, test))]
fn task_xml(sid: &str, powershell: &str) -> Vec<u8> {
    use base64::Engine;

    let script: Vec<u8> = WORKER.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let script = base64::engine::general_purpose::STANDARD.encode(script);
    let powershell = powershell
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <RegistrationTrigger><Delay>PT1M</Delay></RegistrationTrigger>
    <TimeTrigger>
      <Repetition><Interval>PT15M</Interval></Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="HrafnUser">
      <UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT5M</ExecutionTimeLimit>
  </Settings>
  <Actions Context="HrafnUser">
    <Exec>
      <Command>{powershell}</Command>
      <Arguments>-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {script}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    );
    // schtasks passes the document to Task Scheduler as Unicode text. Match
    // the native reader with a UTF-16LE BOM and a UTF-16 XML declaration.
    [0xff, 0xfe]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

#[cfg(windows)]
pub(super) fn disable() -> Result<(), String> {
    if !is_registered() {
        return Ok(());
    }
    run(schtasks()?.args(["/Delete", "/TN", &task_name()?, "/F"]))
}

#[cfg(windows)]
pub(super) fn is_registered() -> bool {
    let query =
        || schtasks().and_then(|mut command| run(command.args(["/Query", "/TN", &task_name()?])));
    query().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn scheduled_command_handles_spaces_percent_and_literal_environment_syntax() {
        let unit = linux_service("/tmp/a 100% $HOME \"quoted\"/hrafn");
        assert!(unit.contains(
            r#"ExecStart=:/usr/bin/env -- "/tmp/a 100%% $HOME \"quoted\"/hrafn" update _scheduled"#
        ));
    }

    #[test]
    fn windows_task_xml_uses_bom_marked_utf16_and_preserves_the_command_path() {
        let bytes = task_xml("S-1-5-21-123", r"C:\München & tools\powershell.exe");
        assert_eq!(&bytes[..2], &[0xff, 0xfe]);
        let words: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let xml = String::from_utf16(&words).unwrap();
        assert!(xml.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#));
        assert!(xml.contains(r"<Command>C:\München &amp; tools\powershell.exe</Command>"));
        assert!(xml.contains("<UserId>S-1-5-21-123</UserId>"));
    }
}
