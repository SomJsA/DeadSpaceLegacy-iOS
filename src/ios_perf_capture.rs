/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Per-launch diagnostics for the iOS performance package.
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use touchHLE::ios_frame_stages::{self, FrameStageSample};

#[cfg(feature = "ios-perf-3x")]
const SAMPLE_LIMIT: usize = 3 * 60 * 60;
#[cfg(not(feature = "ios-perf-3x"))]
const SAMPLE_LIMIT: usize = 600;

extern "C" {
    fn touchhle_ios_perf_memory(resident: *mut u64, footprint: *mut u64) -> bool;
    fn touchhle_ios_perf_thermal_state() -> i32;
    fn touchhle_ios_perf_low_power_mode_enabled() -> bool;
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    sampler: Option<JoinHandle<io::Result<()>>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(sampler) = self.sampler.take() {
            sampler.thread().unpark();
            match sampler.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("[IOSPerf] process sampler stopped: {error}"),
                Err(_) => eprintln!("[IOSPerf] process sampler panicked"),
            }
        }
        eprintln!("[IOSPerf] CAPTURE_END");
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn micros(value: libc::timeval) -> i64 {
    value.tv_sec as i64 * 1_000_000 + i64::from(value.tv_usec)
}

fn write_sample(
    out: &mut BufWriter<File>,
    start: Instant,
    previous_low_power_mode: &mut Option<bool>,
    gameplay_swaps: &mut Option<BufWriter<File>>,
) -> io::Result<()> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    let mut rss = 0;
    let mut footprint = 0;
    let memory_ok = unsafe { touchhle_ios_perf_memory(&mut rss, &mut footprint) };
    let (user, system) = if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
        let usage = unsafe { usage.assume_init() };
        (micros(usage.ru_utime), micros(usage.ru_stime))
    } else {
        (-1, -1)
    };
    let (presents, swaps) = touchHLE::ios_performance_present_counts();
    let gameplay_sample = gameplay_swaps
        .as_mut()
        .and_then(|out| touchHLE::ios_gameplay_swap_count().map(|frames| (out, frames)));
    let thermal = unsafe { touchhle_ios_perf_thermal_state() };
    let low_power_mode = unsafe { touchhle_ios_perf_low_power_mode_enabled() };
    let sampled_at = unix_ms();
    let elapsed_ms = start.elapsed().as_millis();
    write!(
        out,
        "{},{},{},{},{},{},{},{},{},{}",
        elapsed_ms,
        sampled_at,
        presents,
        swaps,
        user,
        system,
        if memory_ok { rss as i64 } else { -1 },
        if memory_ok { footprint as i64 } else { -1 },
        thermal,
        u8::from(low_power_mode),
    )?;

    #[cfg(feature = "ios-perf-3x")]
    {
        let (draws, submitted_elements, chapter, foreground) = touchHLE::ios_playtest_activity();
        write!(out, ",{draws},{submitted_elements},{chapter},{foreground}")?;
    }
    writeln!(out)?;
    out.flush()?;
    if let Some((out, frames)) = gameplay_sample {
        if let Err(error) =
            writeln!(out, "{elapsed_ms},{sampled_at},{frames}").and_then(|_| out.flush())
        {
            eprintln!("[IOSPerf] gameplay swap capture stopped: {error}");
            *gameplay_swaps = None;
        }
    }
    if previous_low_power_mode.replace(low_power_mode) != Some(low_power_mode) {
        eprintln!(
            "[IOSPerf] POWER_STATE pid={} unix_ms={sampled_at} thermal_state={thermal} low_power_mode={low_power_mode}",
            std::process::id(),
        );
    }
    Ok(())
}

fn start_gameplay_swaps(folder: &Path) -> io::Result<Option<BufWriter<File>>> {
    if touchHLE::ios_gameplay_swap_count().is_none() {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join("gameplay-swaps.csv"))?;
    let mut out = BufWriter::new(file);
    writeln!(out, "elapsed_ms,unix_ms,distinct_gameplay_frames_swap_returned")?;
    out.flush()?;
    Ok(Some(out))
}

fn start_frame_stages(
    folder: &Path,
) -> io::Result<Option<(BufWriter<File>, Receiver<FrameStageSample>)>> {
    if std::env::var("TOUCHHLE_IOS_FRAME_STAGE_TRACE").as_deref() != Ok("1") {
        return Ok(None);
    }
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join("frame-stages.csv"))?,
    );
    let trace_waits = std::env::var("TOUCHHLE_IOS_FRAME_WAIT_TRACE").as_deref() == Ok("1");
    if trace_waits {
        writeln!(
            out,
            "{},{}",
            FrameStageSample::HEADER,
            FrameStageSample::WAIT_HEADER
        )?;
    } else {
        writeln!(out, "{}", FrameStageSample::HEADER)?;
    }
    out.flush()?;
    Ok(ios_frame_stages::start(trace_waits).map(|receiver| (out, receiver)))
}

fn write_frame_stages(
    out: &mut BufWriter<File>,
    receiver: &Receiver<FrameStageSample>,
) -> io::Result<()> {
    for sample in receiver.try_iter().take(256) {
        sample.write_csv(out)?;
    }
    out.flush()
}

#[cfg(feature = "ios-perf-3x")]
fn start_swap_trace(
    folder: &Path,
    started: Instant,
) -> io::Result<Option<(BufWriter<File>, Receiver<touchHLE::GameplaySwapSample>)>> {
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join("gameplay-frame-times.csv"))?,
    );
    writeln!(out, "sequence,guest_frame,elapsed_us")?;
    out.flush()?;
    Ok(touchHLE::start_ios_gameplay_swap_trace(started).map(|receiver| (out, receiver)))
}

#[cfg(feature = "ios-perf-3x")]
fn write_swap_trace(
    out: &mut BufWriter<File>,
    receiver: &Receiver<touchHLE::GameplaySwapSample>,
) -> io::Result<()> {
    for sample in receiver.try_iter().take(256) {
        writeln!(out, "{},{},{}", sample.sequence, sample.guest_frame, sample.elapsed_us)?;
    }
    out.flush()
}

#[cfg(all(feature = "ios-perf-3x", feature = "cpu-aot-strict"))]
fn start_hotspot_trace(
    folder: &Path,
    start: Instant,
) -> io::Result<Option<(BufWriter<File>, Receiver<touchHLE::aot_guest_hotspots::Batch>)>> {
    use touchHLE::aot_guest_hotspots;

    if std::env::var("TOUCHHLE_DS_AOT_HOTSPOTS").as_deref() == Ok("0") {
        return Ok(None);
    }
    let mut out = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join("guest-thread3-hotspots.bin"))?,
    );
    aot_guest_hotspots::write_header(&mut out)?;
    out.flush()?;
    Ok(aot_guest_hotspots::start_trace(start).map(|receiver| (out, receiver)))
}

pub fn start(documents: &Path) -> io::Result<Capture> {
    let started_at = unix_ms();
    let start = Instant::now();
    let captures = documents.join("Performance");
    fs::create_dir_all(&captures)?;
    let folder = captures.join(format!("{}-{}", started_at, std::process::id()));
    fs::create_dir(&folder)?;

    let log_offset = fs::metadata(documents.join("host-log.txt"))?.len();
    let metadata = format!(
        "format=1\nstarted_unix_ms={}\npid={}\nhost_log_offset={}\nsource_commit={}\nthermal_state=0:nominal,1:fair,2:serious,3:critical\nsampling_limit_seconds={}\n",
        started_at, std::process::id(), log_offset,
        option_env!("GITHUB_SHA").unwrap_or("local-build"),
        SAMPLE_LIMIT,
    );
    #[cfg(feature = "ios-perf-3x")]
    let metadata = metadata + "profile=long-play-v1\n";
    fs::write(folder.join("capture.txt"), metadata)?;
    #[cfg(feature = "ios-perf-3x")]
    std::env::set_var("TOUCHHLE_IOS_GAMEPLAY_SWAP_TRACE", "1");
    let cpu_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(folder.join("process.csv"))?;
    let mut cpu = BufWriter::new(cpu_file);
    write!(cpu, "elapsed_ms,unix_ms,guest_present_attempts,host_swap_calls,user_cpu_us,system_cpu_us,resident_bytes,physical_footprint_bytes,thermal_state,low_power_mode")?;
    #[cfg(feature = "ios-perf-3x")]
    write!(cpu, ",guest_draw_requests,submitted_elements,last_observed_chapter,foreground")?;
    writeln!(cpu)?;
    cpu.flush()?;
    let mut gameplay_swaps = start_gameplay_swaps(&folder).unwrap_or_else(|error| {
        eprintln!("[IOSPerf] gameplay swap capture unavailable: {error}");
        None
    });
    let mut frame_stages = start_frame_stages(&folder).unwrap_or_else(|error| {
        eprintln!("[IOSPerf] frame stage capture unavailable: {error}");
        None
    });
    #[cfg(feature = "ios-perf-3x")]
    let mut swap_trace = start_swap_trace(&folder, start).unwrap_or_else(|error| {
        eprintln!("[IOSPerf] gameplay frame timeline unavailable: {error}");
        None
    });
    #[cfg(all(feature = "ios-perf-3x", feature = "cpu-aot-strict"))]
    let mut hotspots = start_hotspot_trace(&folder, start).unwrap_or_else(|error| {
        eprintln!("[IOSPerf] guest hotspot capture unavailable: {error}");
        None
    });

    std::env::set_var("TOUCHHLE_DS_FRAME_TIMES", folder.join("frames.csv"));
    if std::env::var_os("TOUCHHLE_DS_STARTUP_REPORT").is_none() {
        std::env::set_var("TOUCHHLE_DS_STARTUP_REPORT", folder.join("startup.json"));
    }
    std::env::set_var("TOUCHHLE_DS_EXECUTION_PROFILE", "1");
    if std::env::var_os("TOUCHHLE_DS_EXECUTION_PROFILE_SAMPLE_SHIFT").is_none() {
        std::env::set_var("TOUCHHLE_DS_EXECUTION_PROFILE_SAMPLE_SHIFT", if cfg!(feature = "ios-perf-3x") { "9" } else { "6" });
    }
    std::env::set_var("TOUCHHLE_DS_TEXTURE_CAPS", "1");
    if std::env::var("TOUCHHLE_DS_GUEST_PC_PROFILE").as_deref() == Ok("1") {
        std::env::set_var("TOUCHHLE_DS_GUEST_PC_FILE", folder.join("guest-pcs.bin"));
    }
    eprintln!("[IOSPerf] CAPTURE_BEGIN {}", folder.display());
    #[cfg(all(feature = "ios-perf-3x", feature = "cpu-aot-strict"))]
    if hotspots.is_some() {
        eprintln!("[IOSPerf] guest thread 3 AOT dispatch sampling active (guest-thread3-hotspots.bin)");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let sampler = thread::Builder::new()
        .name("ios-perf".into())
        .spawn(move || {
            let mut previous_low_power_mode = None;
            for _ in 0..SAMPLE_LIMIT {
                write_sample(
                    &mut cpu,
                    start,
                    &mut previous_low_power_mode,
                    &mut gameplay_swaps,
                )?;
                if let Some((out, receiver)) = frame_stages.as_mut() {
                    if let Err(error) = write_frame_stages(out, receiver) {
                        eprintln!("[IOSPerf] frame stage capture stopped: {error}");
                        frame_stages = None;
                    }
                }
                #[cfg(feature = "ios-perf-3x")]
                if let Some((out, receiver)) = swap_trace.as_mut() {
                    if let Err(error) = write_swap_trace(out, receiver) {
                        eprintln!("[IOSPerf] gameplay frame timeline stopped: {error}");
                        swap_trace = None;
                    }
                }
                #[cfg(all(feature = "ios-perf-3x", feature = "cpu-aot-strict"))]
                if let Some((out, receiver)) = hotspots.as_mut() {
                    let written = receiver
                        .try_iter()
                        .take(4)
                        .try_for_each(|batch| batch.write(out))
                        .and_then(|()| out.flush());
                    if let Err(error) = written {
                        eprintln!("[IOSPerf] guest hotspot capture stopped: {error}");
                        hotspots = None;
                    }
                }
                if thread_stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                thread::park_timeout(Duration::from_secs(1));
            }
            eprintln!("[IOSPerf] long-play capture reached its sampling limit");
            Ok(())
        })?;
    Ok(Capture {
        stop,
        sampler: Some(sampler),
    })
}
