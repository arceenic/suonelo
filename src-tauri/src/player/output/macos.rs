use super::{
    AudioFrames, AudioSink, GainPolicy, EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput,
    OutputRequest, PcmTarget, signal_path, write_pcm_bytes,
};
use crate::player::dto::{AudioDeviceDto, SignalPathDto, SignalPathMode};
use objc2::rc::Retained;
use objc2_audio_toolbox as at;
use objc2_core_audio as ca;
use objc2_core_audio_types as cat;
use objc2_foundation::NSString;
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, copy_nonoverlapping, null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const SYS: ca::AudioObjectID = ca::kAudioObjectSystemObject as ca::AudioObjectID;
const GLOBAL: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeGlobal;
const OUTPUT: ca::AudioObjectPropertyScope = ca::kAudioObjectPropertyScopeOutput;
const RING_CAP: usize = 1 << 19;

fn addr(sel: ca::AudioObjectPropertySelector, scope: ca::AudioObjectPropertyScope) -> ca::AudioObjectPropertyAddress {
    ca::AudioObjectPropertyAddress { mSelector: sel, mScope: scope, mElement: ca::kAudioObjectPropertyElementMain }
}

fn get_prop<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress) -> Result<T, String> {
    let mut size = size_of::<T>() as u32;
    let mut val: T = unsafe { zeroed() };
    let s = unsafe { ca::AudioObjectGetPropertyData(obj, NonNull::from(&a), 0, null(), NonNull::from(&mut size), NonNull::from(&mut val).cast()) };
    if s == 0 { Ok(val) } else { Err(format!("CoreAudio property error {s}")) }
}

fn set_prop<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress, val: &T) -> i32 {
    unsafe { ca::AudioObjectSetPropertyData(obj, NonNull::from(&a), 0, null(), size_of::<T>() as u32, NonNull::from(val).cast()) }
}

fn get_prop_vec<T: Copy>(obj: ca::AudioObjectID, a: ca::AudioObjectPropertyAddress) -> Result<Vec<T>, String> {
    let mut size = 0_u32;
    let s = unsafe { ca::AudioObjectGetPropertyDataSize(obj, NonNull::from(&a), 0, null(), NonNull::from(&mut size)) };
    if s != 0 || size == 0 { return if s == 0 { Ok(Vec::new()) } else { Err(format!("CoreAudio size error {s}")) }; }
    let mut buf = vec![unsafe { zeroed::<T>() }; (size as usize) / size_of::<T>()];
    let Some(ptr) = NonNull::new(buf.as_mut_ptr().cast::<c_void>()) else { return Ok(Vec::new()) };
    if unsafe { ca::AudioObjectGetPropertyData(obj, NonNull::from(&a), 0, null(), NonNull::from(&mut size), ptr) } == 0 {
        buf.truncate((size as usize) / size_of::<T>());
        Ok(buf)
    } else { Err("CoreAudio vec error".into()) }
}

fn cf_str(obj: ca::AudioObjectID, sel: ca::AudioObjectPropertySelector) -> Option<String> {
    let ptr: *mut c_void = get_prop(obj, addr(sel, GLOBAL)).ok()?;
    Some(unsafe { Retained::<NSString>::from_raw(ptr.cast()) }?.to_string())
}

fn has_output_channels(dev: ca::AudioObjectID) -> bool {
    let a = addr(ca::kAudioDevicePropertyStreamConfiguration, OUTPUT);
    let mut size = 0_u32;
    if unsafe { ca::AudioObjectGetPropertyDataSize(dev, NonNull::from(&a), 0, null(), NonNull::from(&mut size)) } != 0 || size < size_of::<cat::AudioBufferList>() as u32 { return false; }
    let mut raw = vec![0_u8; size as usize];
    let Some(ptr) = NonNull::new(raw.as_mut_ptr().cast::<c_void>()) else { return false };
    if unsafe { ca::AudioObjectGetPropertyData(dev, NonNull::from(&a), 0, null(), NonNull::from(&mut size), ptr) } != 0 { return false; }
    let list = unsafe { &*(raw.as_ptr().cast::<cat::AudioBufferList>()) };
    unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize) }.iter().any(|b| b.mNumberChannels > 0)
}

fn hog_scope(dev: ca::AudioObjectID) -> Option<ca::AudioObjectPropertyScope> {
    [OUTPUT, GLOBAL].into_iter().find(|&scope| {
        let (a, mut settable) = (addr(ca::kAudioDevicePropertyHogMode, scope), 0_u8);
        let has_prop = unsafe { ca::AudioObjectHasProperty(dev, NonNull::from(&a)) };
        has_prop
            && unsafe {
                ca::AudioObjectIsPropertySettable(
                    dev,
                    NonNull::from(&a),
                    NonNull::from(&mut settable),
                )
            } == 0
            && settable != 0
    })
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    let def: ca::AudioObjectID = get_prop(SYS, addr(ca::kAudioHardwarePropertyDefaultOutputDevice, GLOBAL)).unwrap_or(0);
    let ids: Vec<ca::AudioObjectID> = get_prop_vec(SYS, addr(ca::kAudioHardwarePropertyDevices, GLOBAL)).unwrap_or_default();
    Ok(ids.into_iter().filter(|&d| has_output_channels(d)).map(|dev| {
        let id = cf_str(dev, ca::kAudioDevicePropertyDeviceUID).unwrap_or_else(|| dev.to_string());
        let name = cf_str(dev, ca::kAudioObjectPropertyName).unwrap_or_else(|| id.clone());
        AudioDeviceDto { id, name, is_default: dev == def, supports_exclusive: hog_scope(dev).is_some() }
    }).collect())
}

fn resolve_device(device_id: Option<&str>) -> Result<ca::AudioObjectID, String> {
    match device_id {
        None => get_prop(SYS, addr(ca::kAudioHardwarePropertyDefaultOutputDevice, GLOBAL)),
        Some(target) => get_prop_vec(SYS, addr(ca::kAudioHardwarePropertyDevices, GLOBAL))?.into_iter()
            .find(|&d| has_output_channels(d) && cf_str(d, ca::kAudioDevicePropertyDeviceUID).as_deref() == Some(target))
            .ok_or_else(|| "Selected audio device not found.".into()),
    }
}

struct HogGuard { dev: ca::AudioObjectID, scope: ca::AudioObjectPropertyScope, restore: Option<(ca::AudioObjectID, cat::AudioStreamBasicDescription)> }
impl Drop for HogGuard {
    fn drop(&mut self) {
        if let Some((stream, prev)) = self.restore { set_prop(stream, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL), &prev); }
        let release: libc::pid_t = -1;
        set_prop(self.dev, addr(ca::kAudioDevicePropertyHogMode, self.scope), &release);
    }
}

fn acquire_hog(dev: ca::AudioObjectID) -> Result<HogGuard, String> {
    let scope = hog_scope(dev).ok_or_else(|| "Device does not support hog mode.".to_string())?;
    let a = addr(ca::kAudioDevicePropertyHogMode, scope);
    let (pid, cur) = (unsafe { libc::getpid() }, get_prop::<libc::pid_t>(dev, a)?);
    if cur != -1 && cur != pid { return Err("Audio device is hogged by another process.".into()); }
    if set_prop(dev, a, &pid) != 0 { return Err("Failed to acquire CoreAudio hog mode.".into()); }
    let guard = HogGuard { dev, scope, restore: None };
    if get_prop::<libc::pid_t>(dev, a)? != pid { return Err("Hog mode lock was not granted.".into()); }
    Ok(guard)
}

unsafe extern "C-unwind" fn rate_listener(_: ca::AudioObjectID, _: u32, _: NonNull<ca::AudioObjectPropertyAddress>, ctx: *mut c_void) -> i32 {
    if let Some(pair) = unsafe { (ctx as *const (Mutex<bool>, Condvar)).as_ref() } && let Ok(mut ready) = pair.0.lock() { *ready = true; pair.1.notify_all(); }
    0
}

fn switch_sample_rate(dev: ca::AudioObjectID, rate: f64) -> Result<(), String> {
    let ranges: Vec<cat::AudioValueRange> = get_prop_vec(dev, addr(ca::kAudioDevicePropertyAvailableNominalSampleRates, GLOBAL))?;
    if !ranges.iter().any(|r| (r.mMinimum - 0.5..=r.mMaximum + 0.5).contains(&rate) || r.mMinimum == 0.0) { return Err("Sample rate unsupported.".into()); }
    let a = addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL);
    if (get_prop::<f64>(dev, a)? - rate).abs() <= 0.5 { return Ok(()); }
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let ctx = Arc::into_raw(pair.clone()) as *mut c_void;
    let added = unsafe { ca::AudioObjectAddPropertyListener(dev, NonNull::from(&a), Some(rate_listener), ctx) } == 0;
    let set_status = set_prop(dev, a, &rate);
    if set_status == 0 {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut guard = pair.0.lock().unwrap_or_else(|p| p.into_inner());
        while Instant::now() < deadline && !get_prop::<f64>(dev, a).is_ok_and(|n| (n - rate).abs() <= 0.5) {
            guard = pair.1.wait_timeout(guard, deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(50))).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
    if added { unsafe { ca::AudioObjectRemovePropertyListener(dev, NonNull::from(&a), Some(rate_listener), ctx) }; }
    unsafe { drop(Arc::from_raw(ctx as *const (Mutex<bool>, Condvar))) };
    if set_status == 0 && (get_prop::<f64>(dev, a)? - rate).abs() <= 0.5 { Ok(()) } else { Err("Sample rate switch timed out.".into()) }
}

fn match_pcm_target(asbd: &cat::AudioStreamBasicDescription, req: &OutputRequest) -> Option<(PcmTarget, u8)> {
    let bad = cat::kAudioFormatFlagIsFloat | cat::kAudioFormatFlagIsBigEndian | cat::kAudioFormatFlagIsNonInterleaved;
    if asbd.mFormatID != cat::kAudioFormatLinearPCM || (asbd.mFormatFlags & bad) != 0 || (asbd.mFormatFlags & cat::kAudioFormatFlagIsSignedInteger) == 0 || asbd.mChannelsPerFrame != u32::from(req.channels) {
        return None;
    }
    match (asbd.mBitsPerChannel, asbd.mBytesPerFrame.checked_div(asbd.mChannelsPerFrame)?) {
        (16, 2) if req.bits_per_sample <= 16 => Some((PcmTarget::S16Le, 0)),
        (24, 3) => Some((PcmTarget::S24PackedLe, 1)),
        (24, 4) if (asbd.mFormatFlags & cat::kAudioFormatFlagIsAlignedHigh) != 0 => Some((PcmTarget::S24In32MsbLe, 2)),
        (24, 4) => Some((PcmTarget::S24In32LsbLe, 3)),
        (32, 4) => Some((PcmTarget::S24In32MsbLe, 4)),
        _ => None,
    }
}

fn configure_exclusive_stream(dev: ca::AudioObjectID, req: &OutputRequest, hog: &mut HogGuard) -> Result<(cat::AudioStreamBasicDescription, PcmTarget), String> {
    let stream = *get_prop_vec::<ca::AudioObjectID>(dev, addr(ca::kAudioDevicePropertyStreams, OUTPUT))?.first().ok_or_else(|| "No CoreAudio output stream.".to_string())?;
    let current: cat::AudioStreamBasicDescription = get_prop(stream, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL))?;
    let avail: Vec<ca::AudioStreamRangedDescription> = get_prop_vec(stream, addr(ca::kAudioStreamPropertyAvailablePhysicalFormats, GLOBAL))?;
    let rate = f64::from(req.sample_rate);
    let mut best: Option<(u8, cat::AudioStreamBasicDescription, PcmTarget)> = None;
    for r in avail {
        let rate_ok = (r.mFormat.mSampleRate - rate).abs() <= 0.5 || r.mFormat.mSampleRate == 0.0 || (r.mSampleRateRange.mMinimum - 0.5..=r.mSampleRateRange.mMaximum + 0.5).contains(&rate);
        if let (true, Some((target, prio))) = (rate_ok, match_pcm_target(&r.mFormat, req)) {
            let score = prio + if (r.mFormat.mFormatFlags & cat::kAudioFormatFlagIsNonMixable) != 0 { 0 } else { 10 };
            if best.is_none_or(|(b, _, _)| score < b) { let mut fmt = r.mFormat; fmt.mSampleRate = rate; best = Some((score, fmt, target)); }
        }
    }
    let (_, fmt, target) = best.ok_or_else(|| "No exclusive integer physical format available.".to_string())?;
    if set_prop(stream, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL), &fmt) != 0 { return Err("Failed to set physical stream format.".into()); }
    hog.restore = Some((stream, current));
    Ok((fmt, target))
}

struct RingBuffer { buf: UnsafeCell<[u8; RING_CAP]>, head: AtomicUsize, tail: AtomicUsize, frame_bytes: usize }
unsafe impl Send for RingBuffer {}
unsafe impl Sync for RingBuffer {}
impl RingBuffer {
    fn new(frame_bytes: usize) -> Self { Self { buf: UnsafeCell::new([0; RING_CAP]), head: AtomicUsize::new(0), tail: AtomicUsize::new(0), frame_bytes } }
    fn write(&self, data: &[u8]) -> usize {
        let (head, tail) = (self.head.load(Ordering::Acquire), self.tail.load(Ordering::Relaxed));
        let take = ((RING_CAP - tail.wrapping_sub(head)) / self.frame_bytes * self.frame_bytes).min(data.len() / self.frame_bytes * self.frame_bytes);
        if take == 0 { return 0; }
        let (idx, dst) = (tail % RING_CAP, self.buf.get().cast::<u8>());
        let first = take.min(RING_CAP - idx);
        unsafe { copy_nonoverlapping(data.as_ptr(), dst.add(idx), first); if take > first { copy_nonoverlapping(data.as_ptr().add(first), dst, take - first); } }
        self.tail.store(tail.wrapping_add(take), Ordering::Release);
        take
    }
    fn read(&self, out: &mut [u8]) -> usize {
        let (tail, head) = (self.tail.load(Ordering::Acquire), self.head.load(Ordering::Relaxed));
        let take = tail.wrapping_sub(head).min(out.len());
        if take == 0 { return 0; }
        let (idx, src) = (head % RING_CAP, self.buf.get().cast::<u8>() as *const u8);
        let first = take.min(RING_CAP - idx);
        unsafe { copy_nonoverlapping(src.add(idx), out.as_mut_ptr(), first); if take > first { copy_nonoverlapping(src, out.as_mut_ptr().add(first), take - first); } }
        self.head.store(head.wrapping_add(take), Ordering::Release);
        take
    }
}

unsafe extern "C-unwind" fn render_cb(ref_con: NonNull<c_void>, flags: NonNull<at::AudioUnitRenderActionFlags>, _: NonNull<cat::AudioTimeStamp>, _: u32, _: u32, io_data: *mut cat::AudioBufferList) -> i32 {
    let Some(list) = (unsafe { io_data.as_mut() }) else { return 0 };
    if list.mNumberBuffers == 0 || list.mBuffers[0].mData.is_null() { return 0; }
    let ring = unsafe { &*(ref_con.as_ptr() as *const RingBuffer) };
    let buf = unsafe { std::slice::from_raw_parts_mut(list.mBuffers[0].mData.cast::<u8>(), list.mBuffers[0].mDataByteSize as usize) };
    let got = ring.read(buf);
    if got < buf.len() { buf[got..].fill(0); if got == 0 { unsafe { *flags.as_ptr() |= at::AudioUnitRenderActionFlags::UnitRenderAction_OutputIsSilence }; } }
    0
}

fn au_set<T>(unit: at::AudioUnit, prop: at::AudioUnitPropertyID, val: &T) -> bool {
    unsafe { at::AudioUnitSetProperty(unit, prop, at::kAudioUnitScope_Input, 0, (val as *const T).cast(), size_of::<T>() as u32) == 0 }
}

fn open_unit(dev: Option<ca::AudioObjectID>, asbd: cat::AudioStreamBasicDescription, target: PcmTarget, path: SignalPathDto, req: &OutputRequest, hog: Option<HogGuard>) -> Result<OpenedOutput, String> {
    let subtype = if dev.is_some() { at::kAudioUnitSubType_HALOutput } else { at::kAudioUnitSubType_DefaultOutput };
    let desc = at::AudioComponentDescription { componentType: at::kAudioUnitType_Output, componentSubType: subtype, componentManufacturer: at::kAudioUnitManufacturer_Apple, componentFlags: 0, componentFlagsMask: 0 };
    let comp = unsafe { at::AudioComponentFindNext(null_mut(), NonNull::from(&desc)) };
    let mut unit: at::AudioUnit = null_mut();
    if comp.is_null() || unsafe { at::AudioComponentInstanceNew(comp, NonNull::from(&mut unit)) } != 0 || unit.is_null() { return Err("Failed to instantiate CoreAudio unit.".into()); }
    let ring = Box::into_raw(Box::new(RingBuffer::new(target.bytes_per_sample() * usize::from(req.channels))));
    let cb = at::AURenderCallbackStruct { inputProc: Some(render_cb), inputProcRefCon: ring.cast() };
    let ok = dev.is_none_or(|id| au_set(unit, at::kAudioOutputUnitProperty_CurrentDevice, &id))
        && au_set(unit, at::kAudioUnitProperty_StreamFormat, &asbd)
        && au_set(unit, at::kAudioUnitProperty_SetRenderCallback, &cb)
        && unsafe { at::AudioUnitInitialize(unit) } == 0 && unsafe { at::AudioOutputUnitStart(unit) } == 0;
    if !ok {
        unsafe { at::AudioUnitUninitialize(unit); at::AudioComponentInstanceDispose(unit); drop(Box::from_raw(ring)); }
        return Err("Failed to configure CoreAudio AudioUnit.".into());
    }
    let gain_policy = if hog.is_some() { GainPolicy::Preserve } else { GainPolicy::Shared };
    Ok(OpenedOutput { sink: Box::new(CoreAudioSink { unit, ring, _hog: hog, channels: req.channels, sample_rate: req.sample_rate, target, gain_policy, staging: Vec::new(), running: true }), signal_path: path, volume_control: None })
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    let dev = resolve_device(req.device_id.as_deref())?;
    let selected = req.device_id.as_ref().map(|_| dev);
    if req.bit_perfect && req.is_lossless {
        if let Ok(mut hog) = acquire_hog(dev) && switch_sample_rate(dev, f64::from(req.sample_rate)).is_ok() && let Ok((mut asbd, target)) = configure_exclusive_stream(dev, req, &mut hog) {
            asbd.mFormatFlags &= !cat::kAudioFormatFlagIsNonMixable;
            if let Ok(out) = open_unit(Some(dev), asbd, target, signal_path(req, SignalPathMode::BitPerfect, None), req, Some(hog)) { return Ok(out); }
        }
        return open_shared(selected, req, SignalPathMode::FallbackShared, Some(EXCLUSIVE_FALLBACK_REASON.into()));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless { (SignalPathMode::FallbackShared, Some(LOSSY_SHARED_REASON.into())) } else { (SignalPathMode::Shared, None) };
    open_shared(selected, req, mode, reason)
}

fn open_shared(dev: Option<ca::AudioObjectID>, req: &OutputRequest, mode: SignalPathMode, reason: Option<String>) -> Result<OpenedOutput, String> {
    let ch = u32::from(req.channels);
    let asbd = cat::AudioStreamBasicDescription { mSampleRate: f64::from(req.sample_rate), mFormatID: cat::kAudioFormatLinearPCM, mFormatFlags: cat::kAudioFormatFlagIsFloat | cat::kAudioFormatFlagIsPacked, mBytesPerPacket: ch * 4, mFramesPerPacket: 1, mBytesPerFrame: ch * 4, mChannelsPerFrame: ch, mBitsPerChannel: 32, mReserved: 0 };
    open_unit(dev, asbd, PcmTarget::F32Le, signal_path(req, mode, reason), req, None)
}

struct CoreAudioSink { unit: at::AudioUnit, ring: *mut RingBuffer, _hog: Option<HogGuard>, channels: u16, sample_rate: u32, target: PcmTarget, gain_policy: GainPolicy, staging: Vec<u8>, running: bool }
unsafe impl Send for CoreAudioSink {}
impl AudioSink for CoreAudioSink {
    fn write(&mut self, frames: AudioFrames<'_>, volume_bits: &AtomicU32, cancel: &AtomicBool) -> Result<usize, String> {
        let (ch, frame_bytes) = (usize::from(self.channels), self.target.bytes_per_sample() * usize::from(self.channels));
        let total = frames.frame_count(ch);
        self.staging.resize(total * frame_bytes, 0);
        write_pcm_bytes(&mut self.staging, frames, 0, total, ch, self.target, self.gain_policy.with_target(volume_bits));
        let (ring, mut offset) = (unsafe { &*self.ring }, 0_usize);
        while offset < self.staging.len() && !cancel.load(Ordering::Relaxed) {
            let n = ring.write(&self.staging[offset..]);
            offset += n;
            if n == 0 { std::thread::sleep(Duration::from_millis(2)); }
        }
        Ok(offset / frame_bytes)
    }
    fn pause(&mut self) -> Result<(), String> { if self.running { unsafe { at::AudioOutputUnitStop(self.unit) }; self.running = false; } Ok(()) }
    fn resume(&mut self) -> Result<(), String> { if !self.running { if unsafe { at::AudioOutputUnitStart(self.unit) } != 0 { return Err("AudioOutputUnitStart failed.".into()); } self.running = true; } Ok(()) }
    fn flush(&mut self) -> Result<(), String> {
        let was = self.running;
        if was { unsafe { at::AudioOutputUnitStop(self.unit) }; }
        let ring = unsafe { &*self.ring };
        ring.head.store(0, Ordering::Release);
        ring.tail.store(0, Ordering::Release);
        if was && unsafe { at::AudioOutputUnitStart(self.unit) } != 0 { return Err("AudioOutputUnitStart failed.".into()); }
        Ok(())
    }
    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        let (ring, started) = (unsafe { &*self.ring }, Instant::now());
        let max_wait = Duration::from_millis((RING_CAP as u64 * 1000 / (u64::from(self.sample_rate) * u64::from(self.channels) * 2).max(1)) + 150);
        while !cancel.load(Ordering::Relaxed) && started.elapsed() < max_wait && ring.tail.load(Ordering::Acquire) != ring.head.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}
impl Drop for CoreAudioSink {
    fn drop(&mut self) { unsafe { at::AudioOutputUnitStop(self.unit); at::AudioUnitUninitialize(self.unit); at::AudioComponentInstanceDispose(self.unit); drop(Box::from_raw(self.ring)); } }
}
