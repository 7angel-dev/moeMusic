use std::ffi::OsStr;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Constructs a `tokio::process::Command` that never flashes a console window on Windows.
pub fn hidden_tokio_command<S: AsRef<OsStr>>(program: S) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Constructs a `std::process::Command` that never flashes a console window on Windows.
pub fn hidden_std_command<S: AsRef<OsStr>>(program: S) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_command_helpers_preserve_program_and_args() {
        let mut std_cmd = hidden_std_command("yt-dlp");
        std_cmd.arg("--version");
        assert_eq!(std_cmd.get_program(), OsStr::new("yt-dlp"));

        let mut tokio_cmd = hidden_tokio_command("ffmpeg");
        tokio_cmd.arg("-version");
        assert_eq!(tokio_cmd.as_std().get_program(), OsStr::new("ffmpeg"));
    }
}
