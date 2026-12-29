//! Play the service over a socket pair and decode H.264 locally to a null sink.
//! No input, clipboard, windows or files containing pictures.

use source::{Codec, Command, Event, FromSource};
use std::io::{BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let helper = args
        .next()
        .ok_or("usage: view_only <helper> [monitor] [seconds]")?;
    let monitor = args.next().unwrap_or_else(|| "primary".into());
    let seconds = args
        .next()
        .unwrap_or_else(|| "10".into())
        .parse::<u64>()?
        .clamp(1, 50);
    let (mut ours, theirs) = UnixStream::pair()?;
    ours.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut command = Process::new("/bin/sh");
    command.env_clear();
    for key in ["HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command
        .args([
            "-c",
            r#"exec "$0" "$@" 3<&0 0</dev/null"#,
            &helper,
            "--monitor",
            &monitor,
        ])
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .spawn()?;
    drop(command);
    let result = watch(&mut ours, child.id(), Duration::from_secs(seconds));
    let _ = source::write_command(&mut ours, &Command::Stop);
    // Drain any frames already in flight so the helper sees a clean stop.
    let drained = std::io::copy(&mut ours, &mut std::io::sink());
    drop(ours);
    let status = child.wait()?;
    result?;
    drained?;
    if !status.success() {
        return Err(format!("helper exited with {status}").into());
    }
    Ok(())
}

fn watch(socket: &mut UnixStream, pid: u32, duration: Duration) -> Result<()> {
    let ticks = Process::new("getconf").arg("CLK_TCK").output()?;
    let hz = std::str::from_utf8(&ticks.stdout)?.trim().parse::<f64>()?;
    source::write_command(
        socket,
        &Command::Start {
            control: false,
            clipboard: false,
            codec: Codec::H264,
        },
    )?;
    let mut reader = BufReader::new(socket);
    loop {
        match source::read_from_source(&mut reader)? {
            Some(FromSource::Event(Event::Codecs { codecs })) => println!("Codecs {codecs:?}"),
            Some(FromSource::Event(Event::Ready {
                width,
                height,
                input: false,
                codec: Codec::H264,
                encoder,
            })) => {
                println!("Ready {width}x{height} H264 {encoder} input=false");
                break;
            }
            Some(FromSource::Event(Event::Failed { code, message })) => {
                return Err(format!("{code}: {message}").into());
            }
            _ => return Err("expected view-only Ready".into()),
        }
    }
    let mut decoder = Process::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-xerror",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-nostats",
            "-progress",
            "pipe:1",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let before = cpu(pid)?;
    let start = Instant::now();
    let mut frames = 0;
    let stream = (|| -> Result<()> {
        let input = decoder.stdin.as_mut().ok_or("no decoder input")?;
        while start.elapsed() < duration {
            let Some(FromSource::Frame(frame)) = source::read_from_source(&mut reader)? else {
                return Err("expected a frame".into());
            };
            if frames == 0 && !frame.keyframe {
                return Err("no initial keyframe".into());
            }
            input.write_all(&frame.data)?;
            frames += 1;
        }
        Ok(())
    })();
    let elapsed = start.elapsed().as_secs_f64();
    let after = cpu(pid);
    let decoded = decoder.wait_with_output()?;
    stream?;
    let count = std::str::from_utf8(&decoded.stdout)?
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("frame="))
        .ok_or("no decode count")?
        .trim()
        .parse::<u32>()?;
    if !decoded.status.success() || count != frames || count < 2 {
        return Err(format!("{count} decoded out of {frames}").into());
    }
    let percent = (after? - before) as f64 / hz / elapsed * 100.;
    println!(
        "{count}/{frames} decoded in {elapsed:.2}s, {:.2} fps, helper {percent:.1}% of a core",
        f64::from(frames) / elapsed
    );
    Ok(())
}

fn cpu(pid: u32) -> Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let (_, fields) = stat.rsplit_once(')').ok_or("invalid process stats")?;
    let mut fields = fields.split_whitespace().skip(11);
    let user = fields.next().ok_or("missing user time")?.parse::<u64>()?;
    Ok(user + fields.next().ok_or("missing system time")?.parse::<u64>()?)
}
