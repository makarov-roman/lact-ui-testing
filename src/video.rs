//! Records the screen, and shows the frames in which something changed.

use std::{
    fmt::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use tokio::{
    process::{Child, Command},
    time::timeout,
};
use waydriver::{CaptureBackend, PipeWireStream};
use waydriver_capture_mutter::MutterCapture;

/// How much a block of 8x8 pixels has to differ. The compression alone causes small differences.
const CHANGE_THRESHOLD: u32 = 256;
const COLUMNS: u32 = 3;
/// Models get larger images scaled down
const OVERVIEW_SIZE: (u32, u32) = (2100, 1900);
const LABEL_HEIGHT: u32 = 28;

pub struct Recording {
    video: PathBuf,
    size: (u32, u32),
    stream: PipeWireStream,
    recorder: Child,
    /// Which step ran, and when. The first one is the beginning of the video.
    steps: Vec<(Instant, String)>,
}

impl Recording {
    /// The video begins when the screen changes for the first time, see `has_begun`.
    pub async fn start(
        capture: &MutterCapture,
        video: PathBuf,
        size: (u32, u32),
    ) -> anyhow::Result<Self> {
        if video.exists() {
            std::fs::remove_file(&video)?;
        }
        let stream = capture.start_recording_stream().await?;
        match spawn_recorder(&stream, &capture.pipewire_socket(), &video) {
            Ok(recorder) => Ok(Self {
                video,
                size,
                stream,
                recorder,
                steps: Vec::new(),
            }),
            Err(error) => {
                capture.stop_recording_stream(stream).await?;
                Err(error)
            }
        }
    }

    pub fn has_begun(&mut self) -> anyhow::Result<bool> {
        if let Some(status) = self.recorder.try_wait()? {
            bail!("the recorder stopped with {status}, see session.log");
        }
        let has_begun = std::fs::metadata(&self.video).is_ok_and(|file| file.len() > 0);
        if has_begun {
            self.add_step("start".to_owned());
        }
        Ok(has_begun)
    }

    pub fn add_step(&mut self, step: String) {
        self.steps.push((Instant::now(), step));
    }

    /// Adds the video and its overview to the files.
    pub async fn finish(
        mut self,
        capture: &MutterCapture,
        files: &mut Vec<PathBuf>,
    ) -> anyhow::Result<()> {
        let stopped = stop_recorder(&mut self.recorder).await;
        capture.stop_recording_stream(self.stream).await?;
        stopped?;
        files.push(self.video.clone());

        let begin = self.steps.first().context("the recording is empty")?.0;
        let steps: Vec<_> = self
            .steps
            .into_iter()
            .map(|(start, step)| (start.duration_since(begin), step))
            .collect();
        files.extend(overview(&self.video, self.size, &steps).await?);
        Ok(())
    }

    pub async fn cancel(self, capture: &MutterCapture) -> anyhow::Result<()> {
        capture.stop_recording_stream(self.stream).await?;
        Ok(())
    }
}

/// Not the one of waydriver, because its constant frame rate shows a change too early if nothing
/// happened before.
fn spawn_recorder(stream: &PipeWireStream, socket: &Path, video: &Path) -> anyhow::Result<Child> {
    Command::new("gst-launch-1.0")
        .args(["--quiet", "--eos-on-shutdown", "pipewiresrc"])
        .arg(format!("path={}", stream.node_id))
        .args(["always-copy=true", "do-timestamp=true", "!", "queue"])
        .args([
            "!",
            "videoconvert",
            "!",
            "vp8enc",
            "deadline=1",
            "cpu-used=4",
        ])
        .args(["threads=4", "target-bitrate=12000000", "min-quantizer=0"])
        .args(["max-quantizer=10", "!", "webmmux", "!", "filesink"])
        // The size of the file shows that the recording has begun
        .arg("buffer-mode=unbuffered")
        .arg(format!("location={}", video.display()))
        .env(
            "PIPEWIRE_RUNTIME_DIR",
            socket.parent().context("no runtime directory")?,
        )
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("could not run gst-launch-1.0")
}

async fn stop_recorder(recorder: &mut Child) -> anyhow::Result<()> {
    let pid = recorder.id().context("the recorder stopped too early")?;
    Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .await?;
    let status = timeout(Duration::from_secs(10), recorder.wait())
        .await
        .context("the recorder did not stop")??;
    ensure!(
        status.success(),
        "the recorder failed with {status}, see session.log"
    );
    Ok(())
}

/// Saves images with all frames that differ from the one before, with their time and step.
async fn overview(
    video: &Path,
    (width, height): (u32, u32),
    steps: &[(Duration, String)],
) -> anyhow::Result<Vec<PathBuf>> {
    let frame_width = OVERVIEW_SIZE.0 / COLUMNS;
    let frame_height = height * frame_width / width + LABEL_HEIGHT;
    let rows = (OVERVIEW_SIZE.1 / frame_height).max(1);

    let page = |page: u32| video.with_extension(format!("overview-{page}.png"));
    // There may be more pages from an earlier recording with the same name
    for page in (1..).map(page).take_while(|page| page.exists()) {
        std::fs::remove_file(page)?;
    }

    // Files, because the text would need several levels of escaping
    let label = |index: usize| video.with_extension(format!("{index}.txt"));
    let mut filter = format!(
        "mpdecimate=hi={CHANGE_THRESHOLD}:lo={CHANGE_THRESHOLD}:frac=1,\
         scale={frame_width}:-2,pad=iw:ih+{LABEL_HEIGHT}:0:{LABEL_HEIGHT}:0x303030,"
    );
    for (index, (start, step)) in steps.iter().enumerate() {
        let label = label(index);
        std::fs::write(&label, step)?;
        write!(
            filter,
            "drawtext=textfile={}:expansion=none:x=90:y=6:fontsize=16:fontcolor=white:\
             enable='gte(t,{})*lt(t,{})',",
            label.display(),
            start.as_secs_f64(),
            steps
                .get(index + 1)
                .map_or(f64::MAX, |(end, _)| end.as_secs_f64()),
        )?;
    }
    write!(
        filter,
        "drawtext=text='%{{pts\\:flt}}':x=8:y=6:fontsize=16:fontcolor=yellow,\
         tile={COLUMNS}x{rows}:padding=6"
    )?;

    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(video)
        .args(["-vf", &filter, "-fps_mode", "passthrough"])
        .arg(video.with_extension("overview-%d.png"))
        .output()
        .await
        .context("could not run ffmpeg")?;
    for index in 0..steps.len() {
        std::fs::remove_file(label(index))?;
    }
    ensure!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((1..).map(page).take_while(|page| page.exists()).collect())
}
