use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PROPVARIANT, PWSTR};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample,
    IMFSourceReader, IMFSourceReaderEx, IMFTransform, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_NV12, MFSTARTUP_LITE, MFT_FRIENDLY_NAME_Attribute, MF_LOW_LATENCY,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SA_D3D11_AWARE, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READERF_STREAMTICK, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_DISABLE_DXVA,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

pub struct VideoFrame {
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
    pub pts_100ns: i64,
}

struct MfGuard;
impl Drop for MfGuard {
    fn drop(&mut self) {
        // SAFETY: Paired with a successful MFStartup call in VideoDecoder::open.
        unsafe {
            let _ = MFShutdown();
        }
    }
}

pub struct VideoDecoder {
    _mf_guard: MfGuard,
    _dxgi_manager: IMFDXGIDeviceManager,
    reader: IMFSourceReader,
    d3d_device: ID3D11Device,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frame_duration_100ns: i64,
    pub decoder_name: String,
    pub hardware_active: bool,
    pending_first_frame: Option<VideoFrame>,
}

impl VideoDecoder {
    pub fn open(path: &Path, d3d_device: &ID3D11Device) -> Result<Self, String> {
        if !path.exists() {
            return Err(format!("Video file does not exist: {}", path.display()));
        }
        if !path.is_file() {
            return Err(format!("Video path is not a file: {}", path.display()));
        }

        let abs_path = std::fs::canonicalize(path)
            .map_err(|e| format!("Failed to resolve video path {}: {e}", path.display()))?;
        // Strip \\?\ prefix if present so Media Foundation URL handling is clean.
        let path_str = abs_path.to_string_lossy();
        let clean_path = path_str.strip_prefix(r"\\?\").unwrap_or(&path_str);

        // SAFETY: CoInitializeEx initializes COM on the current thread; RPC_E_CHANGED_MODE is acceptable.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        // Media Foundation shares the D3D11 device across its internal worker threads;
        // D3D11 multithread protection is required to prevent race conditions.
        let multithread: ID3D10Multithread = d3d_device
            .cast()
            .map_err(|e| format!("Failed to query ID3D10Multithread on D3D11 device: {e}"))?;
        // SAFETY: multithread is a valid COM interface on d3d_device.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }

        // SAFETY: MFStartup initializes Media Foundation (lite: no network/socket stack) for this process.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
            .map_err(|e| format!("MFStartup failed: {e}"))?;
        let mf_guard = MfGuard;

        let mut reset_token = 0u32;
        let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
        // SAFETY: MFCreateDXGIDeviceManager writes valid token and manager pointers.
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager) }
            .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
        let dxgi_manager = dxgi_manager.ok_or("MFCreateDXGIDeviceManager returned null")?;

        // SAFETY: d3d_device is a valid ID3D11Device; reset_token came from MFCreateDXGIDeviceManager.
        unsafe { dxgi_manager.ResetDevice(d3d_device, reset_token) }
            .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

        let mut attrs: Option<IMFAttributes> = None;
        // SAFETY: MFCreateAttributes allocates a new IMFAttributes store.
        unsafe { MFCreateAttributes(&mut attrs, 4) }
            .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
        let attrs = attrs.ok_or("MFCreateAttributes returned null")?;

        // SAFETY: Setting standard Media Foundation SourceReader attributes.
        unsafe {
            attrs
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &dxgi_manager)
                .map_err(|e| format!("SetUnknown(D3D_MANAGER) failed: {e}"))?;
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(|e| format!("SetUINT32(ENABLE_HARDWARE_TRANSFORMS) failed: {e}"))?;
            attrs
                .SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 0)
                .map_err(|e| format!("SetUINT32(DISABLE_DXVA) failed: {e}"))?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }

        let url = HSTRING::from(clean_path);
        // SAFETY: url is a valid HSTRING and attrs configures D3D11/DXVA hardware decoding.
        let reader: IMFSourceReader = unsafe { MFCreateSourceReaderFromURL(&url, &attrs) }
            .map_err(|e| {
                format!(
                    "Failed to open video '{}' (corrupt, missing codec, or unsupported container): {e}",
                    path.display()
                )
            })?;

        let all_streams = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
        let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

        // Mute all streams (including audio), then enable only the first video stream.
        // SAFETY: reader is a valid IMFSourceReader.
        unsafe {
            reader
                .SetStreamSelection(all_streams, false)
                .map_err(|e| format!("SetStreamSelection(ALL, false) failed: {e}"))?;
            reader
                .SetStreamSelection(first_video, true)
                .map_err(|e| {
                    format!(
                        "No playable video stream found in '{}': {e}",
                        path.display()
                    )
                })?;
        }

        // Request NV12 output so the DXVA H.264 decoder outputs GPU textures directly without CPU conversion.
        // SAFETY: MFCreateMediaType creates a valid IMFMediaType.
        let requested_type: IMFMediaType = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
        // SAFETY: Setting major type Video and subtype NV12.
        unsafe {
            requested_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("SetGUID(MAJOR_TYPE) failed: {e}"))?;
            requested_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| format!("SetGUID(SUBTYPE=NV12) failed: {e}"))?;
            reader
                .SetCurrentMediaType(first_video, None, &requested_type)
                .map_err(|e| {
                    format!(
                        "Unsupported video format in '{}' (failed to negotiate NV12 hardware output): {e}",
                        path.display()
                    )
                })?;
        }

        // Read back the negotiated frame size and frame rate.
        // SAFETY: GetCurrentMediaType returns the active video stream media type.
        let current_type = unsafe { reader.GetCurrentMediaType(first_video) }
            .map_err(|e| format!("GetCurrentMediaType failed: {e}"))?;

        let frame_size = unsafe { current_type.GetUINT64(&MF_MT_FRAME_SIZE) }
            .map_err(|e| format!("Video stream missing frame size: {e}"))?;
        let width = (frame_size >> 32) as u32;
        let height = (frame_size & 0xFFFF_FFFF) as u32;
        if width == 0 || height == 0 {
            return Err(format!("Invalid video dimensions {}x{}", width, height));
        }

        let (fps, frame_duration_100ns) = match unsafe { current_type.GetUINT64(&MF_MT_FRAME_RATE) } {
            Ok(packed) => {
                let num = (packed >> 32) as u32;
                let den = (packed & 0xFFFF_FFFF) as u32;
                if num > 0 && den > 0 {
                    let fps = num as f64 / den as f64;
                    let dur = ((10_000_000.0 * den as f64) / num as f64).round() as i64;
                    (fps, dur.max(1))
                } else {
                    (30.0, 333_333)
                }
            }
            Err(_) => (30.0, 333_333),
        };

        let decoder_name = query_decoder_name(&reader, first_video);

        let mut decoder = Self {
            _mf_guard: mf_guard,
            _dxgi_manager: dxgi_manager,
            reader,
            d3d_device: d3d_device.clone(),
            width,
            height,
            fps,
            frame_duration_100ns,
            decoder_name,
            hardware_active: false,
            pending_first_frame: None,
        };

        // Decode the very first frame immediately to verify IMFDXGIBuffer GPU-backed hardware decoding.
        let first_frame = decoder.read_sample_internal(true)?;
        let Some(frame) = first_frame else {
            return Err(format!(
                "Video file '{}' produced no decodable video frames.",
                path.display()
            ));
        };
        decoder.hardware_active = true;
        decoder.pending_first_frame = Some(frame);

        Ok(decoder)
    }

    /// Reads the next video frame, automatically looping seamlessly at end-of-stream.
    /// Returns `(frame, looped_back)`.
    pub fn next_frame(&mut self) -> Result<(VideoFrame, bool), String> {
        if let Some(first) = self.pending_first_frame.take() {
            return Ok((first, false));
        }

        if let Some(frame) = self.read_sample_internal(false)? {
            return Ok((frame, false));
        }

        // End of stream reached: seek back to 0 and immediately decode frame 0 without dropping a frame.
        let pos = PROPVARIANT::from(0i64);
        // SAFETY: GUID_NULL means 100-nanosecond time units; pos is 0i64.
        unsafe {
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &pos)
                .map_err(|e| format!("Failed to loop video (SetCurrentPosition): {e}"))?;
        }

        let frame = self
            .read_sample_internal(false)?
            .ok_or_else(|| "Video produced no frames after looping back to start".to_string())?;
        Ok((frame, true))
    }

    fn read_sample_internal(&self, verify_device: bool) -> Result<Option<VideoFrame>, String> {
        let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        loop {
            let mut stream_index = 0u32;
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample: Option<IMFSample> = None;

            // SAFETY: ReadSample outputs valid COM IMFSample and status flags.
            unsafe {
                self.reader.ReadSample(
                    first_video,
                    0,
                    Some(&mut stream_index),
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
            }
            .map_err(|e| format!("Media Foundation ReadSample failed (corrupt stream?): {e}"))?;

            if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                return Err("Media Foundation reported MF_SOURCE_READERF_ERROR while decoding".into());
            }
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                return Ok(None);
            }
            if (flags & MF_SOURCE_READERF_STREAMTICK.0 as u32) != 0 {
                continue;
            }

            let Some(sample) = sample else {
                continue;
            };

            // SAFETY: GetBufferByIndex(0) retrieves the primary video buffer without forcing a CPU copy.
            let buffer: IMFMediaBuffer = unsafe { sample.GetBufferByIndex(0) }
                .map_err(|e| format!("IMFSample::GetBufferByIndex(0) failed: {e}"))?;

            // Enforce hardware decoding: buffer MUST implement IMFDXGIBuffer on our D3D11 device.
            let dxgi_buf: IMFDXGIBuffer = buffer.cast().map_err(|_| {
                "Hardware video decoding is NOT active (decoder produced a CPU buffer instead of IMFDXGIBuffer); refusing software fallback."
                    .to_string()
            })?;

            let mut tex_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            // SAFETY: GetResource populates tex_ptr with an AddRef'd ID3D11Texture2D pointer.
            unsafe { dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut tex_ptr) }
                .map_err(|e| format!("IMFDXGIBuffer::GetResource<ID3D11Texture2D> failed: {e}"))?;
            if tex_ptr.is_null() {
                return Err("IMFDXGIBuffer::GetResource returned null ID3D11Texture2D".into());
            }
            // SAFETY: tex_ptr is a non-null, AddRef'd ID3D11Texture2D COM pointer.
            let texture: ID3D11Texture2D = unsafe { ID3D11Texture2D::from_raw(tex_ptr) };
            // SAFETY: GetSubresourceIndex returns the texture array slice index.
            let subresource_index = unsafe { dxgi_buf.GetSubresourceIndex() }
                .map_err(|e| format!("IMFDXGIBuffer::GetSubresourceIndex failed: {e}"))?;

            if verify_device {
                // SAFETY: GetDevice retrieves the ID3D11Device that owns the decoded texture.
                let tex_device = unsafe { texture.GetDevice() }
                    .map_err(|e| format!("ID3D11Texture2D::GetDevice failed: {e}"))?;
                if tex_device.as_raw() != self.d3d_device.as_raw() {
                    return Err(
                        "Decoded texture is not on the shared Intel D3D11 device; refusing fallback."
                            .into(),
                    );
                }
            }

            return Ok(Some(VideoFrame {
                texture,
                subresource_index,
                pts_100ns: timestamp,
            }));
        }
    }
}

fn query_decoder_name(reader: &IMFSourceReader, stream_idx: u32) -> String {
    let Ok(reader_ex) = reader.cast::<IMFSourceReaderEx>() else {
        return "Unknown MFT (IMFSourceReaderEx unavailable)".into();
    };
    let mut guid_category = GUID::zeroed();
    let mut transform: Option<IMFTransform> = None;
    let mut index = 0u32;

    loop {
        // SAFETY: GetTransformForStream enumerates transforms attached to the video stream.
        let res = unsafe {
            reader_ex.GetTransformForStream(
                stream_idx,
                index,
                Some(&mut guid_category),
                &mut transform,
            )
        };
        if res.is_err() {
            break;
        }
        if let Some(mft) = transform.take() {
            // SAFETY: GetAttributes returns the MFT's attribute store if supported.
            if let Ok(attrs) = unsafe { mft.GetAttributes() } {
                let mut name_ptr = PWSTR::null();
                let mut name_len = 0u32;
                // SAFETY: GetAllocatedString allocates a CoTaskMem UTF-16 string.
                let got_name = unsafe {
                    attrs.GetAllocatedString(
                        &MFT_FRIENDLY_NAME_Attribute,
                        &mut name_ptr,
                        &mut name_len,
                    )
                };
                if got_name.is_ok() && !name_ptr.is_null() {
                    // SAFETY: name_ptr is valid for name_len u16s.
                    let name = unsafe {
                        let slice = std::slice::from_raw_parts(name_ptr.0, name_len as usize);
                        let s = String::from_utf16_lossy(slice);
                        CoTaskMemFree(Some(name_ptr.0 as *const _));
                        s
                    };
                    let d3d11_aware = unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0);
                    return format!("{name} (D3D11_AWARE={d3d11_aware})");
                }
            }
        }
        index += 1;
    }

    "Hardware DXVA2/D3D11 Decoder MFT".into()
}
