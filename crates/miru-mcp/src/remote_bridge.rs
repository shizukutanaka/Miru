//! Remote `HostBridge` — connects to a Miru host via the relay protocol.
//!
//! Uses `MIRU_SIGNAL` + `MIRU_HOST_DEVICE_ID` to open a Miru viewer session
//! and forwards MCP tool calls through the encrypted relay.

use anyhow::{bail, Context, Result};
use miru_auth::DeviceIdentity;
use miru_common::{
    message::{
        AudioCodec, ClipboardFormat, ClipboardSync, Features, InputEvent, Msg, VideoCodec,
    },
    session::DeviceId,
};
use miru_transport::{
    handshake::viewer_handshake,
    relay::RelayTransport,
    signaling::{SignalClient, SignalEvent},
};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use tracing::{info, warn};

use crate::server::HostBridge;

/// Maximum frame dimension accepted for conversion into an MCP screenshot.
/// This matches the encoder/capture-side limit already used elsewhere in the
/// tree, so no conforming host frame is rejected by dimension alone.
const MAX_FRAME_DIM: u32 = 32768;
/// RGB memory budget for one decoded frame. The `image` crate's default
/// allocation limit is 512 MiB; making the same budget explicit here keeps the
/// pre-decode dimension check and the decoder's allocation limit aligned.
const MAX_DECODED_RGB_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum PNG screenshot retained and returned by the remote bridge.
/// 32 MiB is the existing per-frame recording cap in miru-client. PNG screen
/// captures are compressed output, not raw pixels, so this leaves ordinary
/// 4K/8K desktop captures ample room while bounding the base64 MCP response.
const MAX_CAPTURE_PNG_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug)]
enum FrameSlot {
    Ready(Vec<u8>),
    /// The newest frame could not be accepted. Returning this error is safer
    /// than falling back to an older frame: a stale screenshot can make an
    /// agent act on UI that is no longer on screen.
    Rejected(String),
}

fn capture_slot(slot: &Option<FrameSlot>) -> Option<Result<Vec<u8>>> {
    match slot {
        Some(FrameSlot::Ready(png)) => Some(Ok(png.clone())),
        Some(FrameSlot::Rejected(reason)) => Some(Err(anyhow::anyhow!(
            "capture_screen: latest host frame rejected: {reason}"
        ))),
        None => None,
    }
}

/// The bridge negotiates JPEG only. Reject any host frame claiming another
/// codec rather than handing attacker-controlled compressed data to a native
/// decoder whose output dimensions cannot be preflighted here.
fn remote_bridge_video_codecs() -> [VideoCodec; 1] {
    [VideoCodec::Jpeg]
}

fn validate_bridge_frame_codec(codec: &VideoCodec) -> Result<()> {
    if *codec != VideoCodec::Jpeg {
        bail!("remote bridge negotiated JPEG but received {codec:?}");
    }
    Ok(())
}

fn validate_decoded_frame_size(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        bail!("decoded frame dimensions must be non-zero (got {width}×{height})");
    }
    if width > MAX_FRAME_DIM || height > MAX_FRAME_DIM {
        bail!(
            "decoded frame dimensions {width}×{height} exceed {MAX_FRAME_DIM} pixel dimension limit"
        );
    }
    let rgb_bytes = u64::from(width) * u64::from(height) * 3;
    if rgb_bytes > MAX_DECODED_RGB_BYTES {
        bail!(
            "decoded frame dimensions {width}×{height} need {rgb_bytes} RGB bytes (limit {MAX_DECODED_RGB_BYTES})"
        );
    }
    Ok(())
}

fn jpeg_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_FRAME_DIM);
    limits.max_image_height = Some(MAX_FRAME_DIM);
    limits.max_alloc = Some(MAX_DECODED_RGB_BYTES);
    limits
}

/// A `HostBridge` backed by a live Miru relay session.
pub struct RemoteBridge {
    relay: Arc<RelayTransport>,
    /// Latest decoded frame as PNG bytes, or the reason it was rejected
    /// (updated by background receive task).
    latest_png: Arc<Mutex<Option<FrameSlot>>>,
    /// Latest clipboard text pushed by host (updated on ClipboardSync).
    latest_clipboard: Arc<Mutex<Option<String>>>,
    host_device_id: String,
}

impl RemoteBridge {
    /// Connect to `host_id` via the signal server at `signal_url`.
    pub async fn connect(signal_url: &str, host_id: &str) -> Result<Self> {
        let identity = DeviceIdentity::generate();
        let viewer_did = DeviceId::new();

        let mut signal = SignalClient::connect_signed(
            signal_url,
            &viewer_did,
            Some(identity.verifying_key.as_bytes()),
            Some(&identity.signing_key),
        )
        .await
        .context("signal connect failed")?;

        while let Some(evt) = signal.next_event().await {
            if matches!(evt, SignalEvent::Registered { .. }) {
                break;
            }
        }
        info!("RemoteBridge: registered as {}", viewer_did);

        signal.request_connect(host_id, "0.0.0.0").await?;

        // Wait for relay offer via ConnectAck then IncomingConnection
        let (relay_addr, relay_port, token) = loop {
            match signal.next_event().await {
                Some(SignalEvent::IncomingConnection { token, relay_addr, relay_port }) => {
                    break (relay_addr, relay_port, token);
                }
                Some(_) => continue,
                None => bail!("signal disconnected before relay offer"),
            }
        };
        info!("RemoteBridge: relay offer {}:{}", relay_addr, relay_port);

        let mut relay = RelayTransport::connect(
            &format!("ws://{relay_addr}:{relay_port}"),
            &token,
            "viewer",
        )
        .await?;

        let viewer_features = Features {
            // MCP screenshots are occasional still images, not an interactive
            // video viewport. Advertise only JPEG so every returned frame can be
            // dimension-preflighted by the image decoder before allocation. VP9
            // dimensions are inside the compressed bitstream; validating them
            // before native decode would require duplicating VP9/VP8 header and
            // reference-frame state here, so this bridge does not accept that
            // decode path.
            codecs: remote_bridge_video_codecs().to_vec(),
            audio_codecs: vec![AudioCodec::Pcm],
            hw_decode: false,
            hw_encode: false,
            clipboard: true,
            file_transfer: false,
            audio: false,
            multi_monitor: false,
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            viewer_handshake(&mut relay, &identity.signing_key, viewer_features),
        )
        .await
        .context("handshake timeout")?
        .context("handshake failed")?;

        relay.install_ciphers(result.tx, result.rx).await;
        info!("RemoteBridge: session established (codec={:?})", result.selected_video_codec);

        let relay = Arc::new(relay);
        let latest_png: Arc<Mutex<Option<FrameSlot>>> = Arc::new(Mutex::new(None));
        let latest_clipboard: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        {
            let relay = Arc::clone(&relay);
            let latest_png = Arc::clone(&latest_png);
            let latest_clipboard = Arc::clone(&latest_clipboard);
            tokio::spawn(async move {
                recv_loop(relay, latest_png, latest_clipboard).await;
            });
        }

        Ok(Self {
            relay,
            latest_png,
            latest_clipboard,
            host_device_id: host_id.to_string(),
        })
    }
}

async fn recv_loop(
    relay: Arc<RelayTransport>,
    latest_png: Arc<Mutex<Option<FrameSlot>>>,
    latest_clipboard: Arc<Mutex<Option<String>>>,
) {
    loop {
        match relay.recv_msg().await {
            Ok(Some(Msg::ClipboardSync(cs))) => {
                if cs.format == ClipboardFormat::Text {
                    const MAX_CLIP_BYTES: usize = 1024 * 1024; // 1 MiB
                    if cs.data.len() <= MAX_CLIP_BYTES {
                        if let Ok(text) = String::from_utf8(cs.data) {
                            *latest_clipboard.lock() = Some(text);
                        }
                    } else {
                        warn!("RemoteBridge: clipboard sync too large ({} bytes), ignored", cs.data.len());
                    }
                }
            }
            Ok(Some(Msg::VideoFrame(vf))) => {
                // The frame header carries the capture dimensions. Checking them
                // before decode avoids work for honest-but-oversized frames; the
                // JPEG parser still re-checks the dimensions encoded in the actual
                // image below because a hostile peer can lie in this metadata.
                if let Err(e) = validate_decoded_frame_size(vf.width, vf.height) {
                    warn!("RemoteBridge: video frame rejected before decode: {e}");
                    *latest_png.lock() = Some(FrameSlot::Rejected(e.to_string()));
                    continue;
                }
                if let Err(e) = validate_bridge_frame_codec(&vf.codec) {
                    warn!("RemoteBridge: video frame rejected before decode: {e}");
                    *latest_png.lock() = Some(FrameSlot::Rejected(e.to_string()));
                    continue;
                }
                match jpeg_to_png(&vf.data) {
                    Ok(png) => *latest_png.lock() = Some(FrameSlot::Ready(png)),
                    Err(e) => {
                        warn!("RemoteBridge: JPEG→PNG conversion failed: {e}");
                        *latest_png.lock() = Some(FrameSlot::Rejected(e.to_string()));
                    }
                }
            }
            Ok(Some(Msg::Close(_))) | Ok(None) => {
                info!("RemoteBridge: relay closed");
                break;
            }
            Ok(Some(_)) => {}
            Err(e) => {
                warn!("RemoteBridge: recv: {e}");
                break;
            }
        }
    }
}

#[async_trait::async_trait]
impl HostBridge for RemoteBridge {
    async fn send_input(&self, evt: InputEvent) -> Result<()> {
        self.relay
            .send_msg(&Msg::InputEvent(evt))
            .await
            .context("send_input relay write")
    }

    async fn send_clipboard(&self, sync: ClipboardSync) -> Result<()> {
        self.relay
            .send_msg(&Msg::ClipboardSync(sync))
            .await
            .context("send_clipboard relay write")
    }

    async fn capture_screen(&self, _disp_idx: u8) -> Result<Vec<u8>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            {
                let guard = self.latest_png.lock();
                if let Some(result) = capture_slot(&guard) {
                    return result;
                }
            }
            if std::time::Instant::now() > deadline {
                bail!("capture_screen: no frame received within 3s");
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    async fn read_clipboard(&self) -> Result<String> {
        // Clear any stale cached value before sending the request. Without this,
        // the polling loop below would immediately return whatever the host
        // pushed in a previous request, not the response to this one.
        *self.latest_clipboard.lock() = None;

        // Ask the host to push its current clipboard; wait up to 2s for the response.
        self.relay.send_msg(&Msg::RequestClipboard).await.context("send RequestClipboard")?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            {
                let guard = self.latest_clipboard.lock();
                if let Some(ref text) = *guard {
                    return Ok(text.clone());
                }
            }
            if std::time::Instant::now() > deadline {
                bail!("read_clipboard: no response from host within 2s");
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    async fn open_url(&self, url: &str) -> Result<()> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            bail!("open_url: only http(s) URLs allowed");
        }
        self.relay
            .send_msg(&Msg::OpenUrl(miru_common::message::OpenUrlRequest {
                url: url.to_string(),
            }))
            .await
            .context("send OpenUrl")
    }

    async fn status(&self) -> Result<Value> {
        Ok(serde_json::json!({
            "bridge": "remote",
            "host_device_id": self.host_device_id,
            "has_frame": matches!(self.latest_png.lock().as_ref(), Some(FrameSlot::Ready(_))),
            "has_clipboard": self.latest_clipboard.lock().is_some(),
        }))
    }
}

fn jpeg_to_png(jpeg: &[u8]) -> Result<Vec<u8>> {
    jpeg_to_png_capped(jpeg, MAX_CAPTURE_PNG_BYTES)
}

fn jpeg_to_png_capped(jpeg: &[u8], png_cap: usize) -> Result<Vec<u8>> {
    use image::ImageReader;
    use std::io::Cursor;

    // Read dimensions before decode. JPEG is a compressed format: a small
    // input can describe a very large bitmap, so the dimension/pixel budget
    // must be enforced before `decode()` allocates the frame.
    let mut probe = ImageReader::new(Cursor::new(jpeg))
        .with_guessed_format()
        .context("JPEG format probe")?;
    probe.limits(jpeg_decode_limits());
    let (width, height) = probe.into_dimensions()?;
    validate_decoded_frame_size(width, height)?;

    let mut reader = ImageReader::new(Cursor::new(jpeg))
        .with_guessed_format()
        .context("JPEG format probe")?;
    reader.limits(jpeg_decode_limits());
    let img = reader.decode().context("JPEG decode")?;

    let mut writer = CappedVecWriter::new(png_cap);
    let encode_result = img.write_to(&mut writer, image::ImageFormat::Png);
    if writer.exceeded() {
        bail!("PNG output too large for {width}×{height} frame (over {png_cap} byte cap)");
    }
    encode_result.context("PNG encode")?;
    Ok(writer.into_inner())
}

/// A cursor-backed Vec writer that fails before growing beyond `cap`.
/// Encoding into an unbounded Vec first would defeat the purpose of the PNG
/// output cap for noise-like frames.
struct CappedVecWriter {
    inner: std::io::Cursor<Vec<u8>>,
    cap: usize,
    exceeded: bool,
}

impl CappedVecWriter {
    fn new(cap: usize) -> Self {
        Self {
            inner: std::io::Cursor::new(Vec::new()),
            cap,
            exceeded: false,
        }
    }
    fn exceeded(&self) -> bool {
        self.exceeded
    }
    fn into_inner(self) -> Vec<u8> {
        self.inner.into_inner()
    }
}

impl std::io::Write for CappedVecWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let end = self.inner.position() as usize + buf.len();
        if end > self.cap {
            self.exceeded = true;
            return Err(std::io::Error::other(format!(
                "PNG output exceeds {} byte cap",
                self.cap
            )));
        }
        std::io::Write::write(&mut self.inner, buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.inner)
    }
}

impl std::io::Seek for CappedVecWriter {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        std::io::Seek::seek(&mut self.inner, pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_jpeg(width: u32, height: u32, quality: u8) -> Vec<u8> {
        use image::{codecs::jpeg::JpegEncoder, ColorType, ImageEncoder};
        let rgb = vec![24u8; (width * height * 3) as usize];
        let mut out = Vec::new();
        let enc = JpegEncoder::new_with_quality(&mut out, quality);
        enc.write_image(&rgb, width, height, ColorType::Rgb8.into())
            .unwrap();
        out
    }

    /// Patch the dimensions in the first JPEG Start Of Frame segment. This
    /// lets the dimension preflight be tested without allocating a bitmap of
    /// the claimed size.
    fn patch_jpeg_dimensions(jpeg: &[u8], width: u32, height: u32) -> Vec<u8> {
        let mut out = jpeg.to_vec();
        assert_eq!(&out[..2], &[0xff, 0xd8], "not a JPEG");
        let mut i = 2usize;
        while i + 4 < out.len() {
            assert_eq!(out[i], 0xff, "bad JPEG marker at {i}");
            let marker = out[i + 1];
            i += 2;
            if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                continue;
            }
            let len = u16::from_be_bytes([out[i], out[i + 1]]) as usize;
            let is_sof = (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker);
            if is_sof {
                out[i + 3..i + 5].copy_from_slice(&(height as u16).to_be_bytes());
                out[i + 5..i + 7].copy_from_slice(&(width as u16).to_be_bytes());
                return out;
            }
            i += len;
        }
        panic!("no JPEG SOF segment found");
    }

    #[test]
    fn small_jpeg_still_converts_to_png() {
        let jpeg = solid_jpeg(8, 8, 80);
        let png = jpeg_to_png(&jpeg).expect("small JPEG should convert");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(png.len() <= MAX_CAPTURE_PNG_BYTES);
    }

    /// Regression for the measured expansion: before the cap a 3.1 MiB noisy
    /// JPEG probe became a 50.3 MiB PNG and was retained as the latest frame.
    /// The production cap is 32 MiB; this test uses a tiny cap so it exercises
    /// the same failure path without allocating tens of megabytes.
    #[test]
    fn png_output_cap_fails_with_reason_before_unbounded_allocation() {
        let jpeg = solid_jpeg(8, 8, 80);
        let err = jpeg_to_png_capped(&jpeg, 16).expect_err("tiny PNG cap must fail");
        assert!(
            err.to_string().contains("PNG output too large"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn pixel_budget_is_enforced_before_jpeg_decode() {
        let jpeg = solid_jpeg(8, 8, 80);
        // 32768×5470 RGB is 537,722,880 bytes, just over the 512 MiB budget.
        let patched = patch_jpeg_dimensions(&jpeg, MAX_FRAME_DIM, 5470);
        let err = jpeg_to_png(&patched).expect_err("over-budget dimensions must fail");
        assert!(
            err.to_string().contains("RGB bytes"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn dimension_cap_is_enforced() {
        let err = validate_decoded_frame_size(MAX_FRAME_DIM + 1, 1)
            .expect_err("dimension beyond cap must fail");
        assert!(
            err.to_string().contains("dimension limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn non_jpeg_frame_codec_is_rejected_before_native_decode() {
        let err = validate_bridge_frame_codec(&VideoCodec::Vp9)
            .expect_err("VP9 must not enter the MCP bridge decoder path");
        assert!(
            err.to_string().contains("negotiated JPEG"),
            "unexpected error: {err}"
        );
        assert!(validate_bridge_frame_codec(&VideoCodec::Jpeg).is_ok());
    }

    #[test]
    fn bridge_advertises_only_self_validating_jpeg_decode_path() {
        assert_eq!(remote_bridge_video_codecs(), [VideoCodec::Jpeg]);
    }

    #[test]
    fn rejected_frame_is_an_error_not_a_stale_capture() {
        let slot = Some(FrameSlot::Rejected("PNG output too large".to_string()));
        let err = capture_slot(&slot)
            .expect("rejected slot should produce a result")
            .expect_err("rejected slot must fail");
        assert!(
            err.to_string().contains("PNG output too large"),
            "unexpected error: {err}"
        );

        let ready = Some(FrameSlot::Ready(vec![1, 2, 3]));
        assert_eq!(capture_slot(&ready).unwrap().unwrap(), vec![1, 2, 3]);
        assert!(capture_slot(&None).is_none());
    }
}
