//! NVIDIA's Audio Effects SDK: finding a card that can run it, getting it (from NVIDIA, in its own installer, only when
//! asked), and running its noise, echo and detail models through the published interface.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_FLAGS, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{HSTRING, PCSTR};

use crate::clean::{Detail, How};

// ---- the card ----------------------------------------------------------------------------------

/// What NVIDIA publishes for each generation: its name, the CUDA versions it covers, the file's name and size.
const PACKAGES: [(&str, std::ops::RangeInclusive<i32>, &str, u64); 4] = [
    ("RTX 20", 75..=75, "Turing", 838_331_416),
    ("RTX 30", 80..=86, "Ampere", 807_453_240),
    ("RTX 40", 89..=89, "Ada", 706_540_584),
    ("RTX 50", 120..=120, "Blackwell", 642_461_744),
];
const SOURCE: &str = "https://international.download.nvidia.com/Windows/broadcast/sdk/AFX";

#[derive(Clone, PartialEq, Debug)]
pub struct Card {
    pub name: String,
    /// Which of `PACKAGES` it needs.
    package: usize,
}

impl Card {
    pub fn series(&self) -> &'static str {
        PACKAGES[self.package].0
    }

    pub fn size(&self) -> u64 {
        PACKAGES[self.package].3
    }

    fn file(&self) -> String {
        format!("2025-01-21_NVIDIA_AFX_SDK_Win_v1.6.1.2-GA_{}.exe", PACKAGES[self.package].2)
    }
}

/// The package for a card of CUDA version `cuda` (major * 10 + minor). GTX 16 cards are Turing without the parts it needs.
fn package(name: &str, cuda: i32) -> Option<usize> {
    if name.contains("GTX") { None } else { PACKAGES.iter().position(|p| p.1.contains(&cuda)) }
}

fn library(path: &str, flags: LOAD_LIBRARY_FLAGS) -> Option<HMODULE> {
    unsafe { LoadLibraryExW(&HSTRING::from(path), None, flags).ok() }
}

/// # Safety
/// `T` must be a function pointer of the type the library documents for `name`.
unsafe fn function<T: Copy>(lib: HMODULE, name: &CStr) -> Option<T> {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    unsafe { GetProcAddress(lib, PCSTR(name.as_ptr().cast())).map(|f| std::mem::transmute_copy(&f)) }
}

/// Ask the graphics driver (its CUDA part) what's in the PC.
fn look() -> Result<Card, String> {
    const NONE: &str = "It needs an NVIDIA RTX card, and there's none in this PC";
    type Get = unsafe extern "system" fn(*mut c_int) -> c_int;
    let lib = library("nvcuda.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok_or(NONE)?;
    unsafe {
        let init: unsafe extern "system" fn(c_uint) -> c_int = function(lib, c"cuInit").ok_or(NONE)?;
        let version: Get = function(lib, c"cuDriverGetVersion").ok_or(NONE)?;
        let count: Get = function(lib, c"cuDeviceGetCount").ok_or(NONE)?;
        let name: unsafe extern "system" fn(*mut c_char, c_int, c_int) -> c_int = function(lib, c"cuDeviceGetName").ok_or(NONE)?;
        let detail: unsafe extern "system" fn(*mut c_int, c_int, c_int) -> c_int = function(lib, c"cuDeviceGetAttribute").ok_or(NONE)?;
        let (mut n, mut driver) = (0, 0);
        if init(0) != 0 || count(&mut n) != 0 {
            return Err(NONE.into());
        }
        for i in 0..n {
            let (mut text, mut major, mut minor) = ([0 as c_char; 100], 0, 0);
            // The CUDA version's two halves are attributes 75 and 76.
            if name(text.as_mut_ptr(), 99, i) != 0 || detail(&mut major, 75, i) != 0 || detail(&mut minor, 76, i) != 0 {
                continue;
            }
            let name = CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned();
            if let Some(package) = package(&name, major * 10 + minor) {
                if version(&mut driver) != 0 || driver < 12_000 {
                    return Err(format!("The driver of your {name} is too old: update it first"));
                }
                return Ok(Card { name, package });
            }
        }
    }
    Err(NONE.into())
}

/// The card that can run it, or why not. None: still looking (off this thread, as the driver takes a moment to wake).
pub fn card() -> Option<&'static Result<Card, String>> {
    static CARD: OnceLock<Result<Card, String>> = OnceLock::new();
    static LOOK: std::sync::Once = std::sync::Once::new();
    LOOK.call_once(|| {
        std::thread::spawn(|| CARD.set(look()));
    });
    CARD.get()
}

// ---- getting it --------------------------------------------------------------------------------

/// Where it's installed.
fn home() -> PathBuf {
    let set = std::env::var_os("NVAFX_SDK_DIR").map(PathBuf::from).filter(|d| d.join("NVAudioEffects.dll").is_file());
    // The installer sets that for programs started later; this one is already running.
    set.unwrap_or_else(|| std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default().join("NVIDIA Corporation").join("NVIDIA Audio Effects SDK"))
}

pub fn installed() -> bool {
    let d = home();
    // The libraries are copied first and the models last.
    d.join("NVAudioEffects.dll").is_file() && d.join("models").join("superres_16kto48k.trtpkg").is_file()
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Idle,
    Loading(f32),
    Checking,
    /// Its installer is open.
    Installing,
    Failed(String),
}

pub static STEP: Mutex<Step> = Mutex::new(Step::Idle);
/// Stops a download; what's here is kept for the next try.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

fn folder() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("Danvinci Dissolve").join("nvidia")
}

/// Fetch NVIDIA's installer for `card`, check it and open it (only ever because the user pressed the button).
pub fn get(card: &Card) {
    let set = |s| *STEP.lock().unwrap() = s;
    CANCEL.store(false, Ordering::Relaxed);
    set(Step::Loading(0.0));
    let r = (|| -> Result<(), String> {
        let (to, part) = (folder().join(card.file()), folder().join(card.file() + ".part"));
        let size = |p: &PathBuf| std::fs::metadata(p).map_or(0, |m| m.len());
        if size(&to) != card.size() {
            std::fs::create_dir_all(folder()).map_err(|e| e.to_string())?;
            let ok = crate::smart::fetch(&format!("{SOURCE}/{}", card.file()), &part, &CANCEL, |here| set(Step::Loading(here as f32 / card.size() as f32))).map_err(|e| e.to_string())?;
            if CANCEL.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            if !ok {
                return Err("the download stopped; check the internet connection. Trying again carries on where it was.".into());
            }
            if size(&part) != card.size() {
                let _ = std::fs::remove_file(&part);
                return Err("NVIDIA sent another file than expected; it may have a newer version".into());
            }
            std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
        }
        set(Step::Checking);
        if !signed_by_nvidia(&to) {
            let _ = std::fs::remove_file(&to);
            return Err("the file isn't signed by NVIDIA, so it was deleted".into());
        }
        open(&to)
    })();
    set(match r {
        Ok(()) => Step::Installing,
        Err(e) if e.is_empty() => Step::Idle,
        Err(e) => Step::Failed(e),
    });
}

/// Once it's installed, its installer isn't needed any more (at the next start, if it's still open now).
pub fn tidy() {
    if installed() {
        let _ = std::fs::remove_dir_all(folder());
        *STEP.lock().unwrap() = Step::Idle;
    }
}

fn signed_by_nvidia(file: &std::path::Path) -> bool {
    use std::os::windows::process::CommandExt;
    // The name goes in through the environment, so nothing in it can be read as a command.
    let ask = "$s = Get-AuthenticodeSignature -LiteralPath $env:DANVINCI_CHECK; if ($s.Status -eq 'Valid') { $s.SignerCertificate.GetNameInfo('SimpleName', $false) }";
    let shell = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_default().join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    let out = std::process::Command::new(shell).args(["-NoProfile", "-NonInteractive", "-Command", ask]).env("DANVINCI_CHECK", file).env_remove("PSModulePath").creation_flags(0x0800_0000).output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "NVIDIA Corporation")
}

/// Open a program the way a double-click does: Windows asks for the administrator if it needs one.
fn open(file: &std::path::Path) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let r = unsafe { ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(file), None, None, SW_SHOWNORMAL) };
    if r.0 as isize > 32 { Ok(()) } else { Err("NVIDIA's installer didn't start".into()) }
}

// ---- running it --------------------------------------------------------------------------------

type Handle = *mut c_void;

#[derive(Clone, Copy)]
struct Api {
    create: unsafe extern "C" fn(*const c_char, *mut Handle) -> c_int,
    destroy: unsafe extern "C" fn(Handle) -> c_int,
    set_text: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_number: unsafe extern "C" fn(Handle, *const c_char, c_uint) -> c_int,
    set_float: unsafe extern "C" fn(Handle, *const c_char, f32) -> c_int,
    get_number: unsafe extern "C" fn(Handle, *const c_char, *mut c_uint) -> c_int,
    load: unsafe extern "C" fn(Handle) -> c_int,
    run: unsafe extern "C" fn(Handle, *const *const f32, *const *mut f32, c_uint, c_uint) -> c_int,
}

fn api() -> Result<Api, String> {
    static API: Mutex<Option<Api>> = Mutex::new(None);
    let mut kept = API.lock().unwrap();
    if let Some(a) = *kept {
        return Ok(a);
    }
    if !installed() {
        return Err("NVIDIA Audio Effects isn't installed on this PC".into());
    }
    let lib = library(&home().join("NVAudioEffects.dll").to_string_lossy(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS).ok_or("NVIDIA Audio Effects didn't start; install it again")?;
    let old = "this version of NVIDIA Audio Effects doesn't fit";
    let a = unsafe {
        Api {
            create: function(lib, c"NvAFX_CreateEffect").ok_or(old)?,
            destroy: function(lib, c"NvAFX_DestroyEffect").ok_or(old)?,
            set_text: function(lib, c"NvAFX_SetString").ok_or(old)?,
            set_number: function(lib, c"NvAFX_SetU32").ok_or(old)?,
            set_float: function(lib, c"NvAFX_SetFloat").ok_or(old)?,
            get_number: function(lib, c"NvAFX_GetU32").ok_or(old)?,
            load: function(lib, c"NvAFX_Load").ok_or(old)?,
            run: function(lib, c"NvAFX_Run").ok_or(old)?,
        }
    };
    *kept = Some(a);
    Ok(a)
}

fn check(status: c_int) -> Result<(), String> {
    Err(match status {
        0 => return Ok(()),
        8 | 10 => "NVIDIA's model didn't load; install NVIDIA Audio Effects again".into(),
        11..=13 => "NVIDIA Audio Effects doesn't support this graphics card".into(),
        14 | 19 | 21 => "the graphics card is out of memory or busy; close something and try again".into(),
        16 => "the graphics driver is too old for NVIDIA Audio Effects".into(),
        n => format!("NVIDIA Audio Effects gave error {n}"),
    })
}

/// A loaded effect for one channel.
struct Effect {
    api: Api,
    handle: Handle,
    /// Samples it takes and gives at a time.
    size: [usize; 2],
    /// How many samples late its sound comes out. Measured (version 1.6.1): it doesn't say.
    late: usize,
}

impl Drop for Effect {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.handle) };
    }
}

impl Effect {
    /// `kind`: the effect's published name. From `rates[0]` to `rates[1]` kHz.
    fn load(kind: &CStr, rates: [u32; 2]) -> Result<Self, String> {
        let api = api()?;
        let name = kind.to_string_lossy();
        let model = if rates[0] == rates[1] { format!("{name}_{}k.trtpkg", rates[0]) } else { format!("{name}_{}kto{}k.trtpkg", rates[0], rates[1]) };
        let model = CString::new(home().join("models").join(model).to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        unsafe {
            let mut e = Effect { api, handle: std::ptr::null_mut(), size: [0; 2], late: match rates {
                [48, 48] => 3360,
                [16, 48] => 2880,
                _ => 960, // 8 to 16
            } };
            if let Err(why) = check((api.create)(kind.as_ptr(), &mut e.handle)) {
                std::mem::forget(e); // there's nothing to destroy
                return Err(why);
            }
            check((api.set_text)(e.handle, c"model_path".as_ptr(), model.as_ptr()))?;
            check((api.set_number)(e.handle, c"input_sample_rate".as_ptr(), rates[0] * 1000))?;
            check((api.set_number)(e.handle, c"output_sample_rate".as_ptr(), rates[1] * 1000))?;
            if rates[0] == rates[1] {
                // All of it: the clip's strength mixes the original back in.
                check((api.set_float)(e.handle, c"intensity_ratio".as_ptr(), 1.0))?;
            }
            check((api.load)(e.handle))?;
            for (n, what) in e.size.iter_mut().zip([c"num_input_samples_per_frame", c"num_output_samples_per_frame"]) {
                let mut v = 0;
                check((api.get_number)(e.handle, what.as_ptr(), &mut v))?;
                *n = v as usize;
            }
            if e.size.contains(&0) {
                return Err("NVIDIA Audio Effects gave no frame size".into());
            }
            Ok(e)
        }
    }

    fn run(&self, x: &[f32]) -> Result<Vec<f32>, String> {
        let [take, give] = self.size;
        // Half a second of near silence first, so nothing of the last piece is left in it. Never NvAFX_Reset: after it
        // `superres` comes out frames off, and closing an effect corrupts memory (1.6.1). More after the end brings out
        // the last of it.
        const REST: usize = 50;
        let mut seed = 1u32;
        let turns = REST + x.len().div_ceil(take) + self.late.div_ceil(give);
        let (mut input, mut out) = (vec![0f32; take], vec![0f32; turns * give]);
        for (x, y) in std::iter::repeat_n(&[][..], REST).chain(x.chunks(take)).chain(std::iter::repeat(&[][..])).zip(out.chunks_exact_mut(give)) {
            for (i, v) in input.iter_mut().enumerate() {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v = x.get(i).copied().unwrap_or(0.0) + (seed as i32 as f32 / i32::MAX as f32) * 1e-5;
            }
            check(unsafe { (self.api.run)(self.handle, [input.as_ptr()].as_ptr(), [y.as_mut_ptr()].as_ptr(), take as c_uint, 1) })?;
        }
        out.drain(..REST * give + self.late);
        Ok(out)
    }
}

/// The effects loaded so far. shortcut: they hold graphics memory until the app closes, drop them after a while if
/// that gets in the way.
#[derive(Default)]
pub struct Rack(HashMap<(&'static CStr, [u32; 2]), Effect>);

impl Rack {
    fn step(&mut self, kind: &'static CStr, rates: [u32; 2], x: &[f32]) -> Result<Vec<f32>, String> {
        let e = match self.0.entry((kind, rates)) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(Effect::load(kind, rates)?),
        };
        e.run(x)
    }

    /// One 48 kHz channel (-1..1), as long as it was.
    pub fn run(&mut self, how: How, x: &[f32]) -> Result<Vec<f32>, String> {
        let kind = match (how.noise, how.echo) {
            (true, true) => Some(c"dereverb_denoiser"),
            (true, false) => Some(c"denoiser"),
            (false, true) => Some(c"dereverb"),
            _ => None,
        };
        // Noise and echo first, while it still has all its tones.
        let mut v = match kind {
            Some(kind) => self.step(kind, [48; 2], x)?,
            None => x.to_vec(),
        };
        if how.detail != Detail::Off {
            v = if how.detail == Detail::Low { fewer(&v, 3) } else { self.step(c"superres", [8, 16], &fewer(&v, 6))? };
            v = self.step(c"superres", [16, 48], &v)?;
        }
        v.resize(x.len(), 0.0);
        Ok(v)
    }
}

/// Every `k`th sample, after taking out what those can't hold.
fn fewer(x: &[f32], k: usize) -> Vec<f32> {
    use std::f32::consts::PI;
    let half = 24 * k as i64;
    // A windowed sinc, a little under the new limit.
    let mut taps: Vec<f32> = (-half..=half)
        .map(|i| {
            let (t, w) = (i as f32 / k as f32 * 0.93, 0.5 + 0.5 * (PI * i as f32 / (half + 1) as f32).cos());
            w * if i == 0 { 1.0 } else { (PI * t).sin() / (PI * t) }
        })
        .collect();
    let sum: f32 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    let at = |i: i64| usize::try_from(i).ok().and_then(|i| x.get(i)).copied().unwrap_or(0.0);
    (0..x.len().div_ceil(k)).map(|n| taps.iter().zip((n * k) as i64 - half..).map(|(t, i)| t * at(i)).sum()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_package_for_each_card() {
        let of = |name, cuda| package(name, cuda).map(|p| PACKAGES[p].2);
        assert_eq!(of("NVIDIA GeForce RTX 2070", 75), Some("Turing"));
        assert_eq!(of("NVIDIA GeForce RTX 3060 Laptop GPU", 86), Some("Ampere"));
        assert_eq!(of("NVIDIA GeForce RTX 4060", 89), Some("Ada"));
        assert_eq!(of("NVIDIA RTX 4000 SFF Ada Generation", 89), Some("Ada"));
        assert_eq!(of("NVIDIA GeForce RTX 5080", 120), Some("Blackwell"));
        assert_eq!((of("NVIDIA GeForce GTX 1660", 75), of("NVIDIA GeForce GTX 1080", 61), of("Something newer", 130)), (None, None, None));
    }

    #[test]
    fn only_nvidias_files_are_opened() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(!signed_by_nvidia(&windows.join("explorer.exe")) && !signed_by_nvidia(&windows.join("nothing.exe")));
        // The real one, while it's here.
        for p in PACKAGES.iter().enumerate().map(|(package, _)| folder().join(Card { name: String::new(), package }.file())).filter(|p| p.is_file()) {
            assert!(signed_by_nvidia(&p));
        }
    }

    #[test]
    fn fewer_samples_keep_what_fits() {
        let tone = |hz: f32| (0..9600).map(|i| (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin()).collect::<Vec<f32>>();
        let peak = |v: &[f32]| v[v.len() / 4..v.len() * 3 / 4].iter().fold(0f32, |a, b| a.max(b.abs()));
        for (k, low, high) in [(3, 6000.0, 9500.0), (6, 3000.0, 5000.0)] {
            let (kept, gone) = (fewer(&tone(low), k), fewer(&tone(high), k));
            assert_eq!(kept.len(), 9600 / k);
            assert!((peak(&kept) - 1.0).abs() < 0.06 && peak(&gone) < 0.02, "{k}: {} {}", peak(&kept), peak(&gone));
            // In step: each sample is the one it stands for.
            assert!(kept.iter().zip(tone(low).iter().step_by(k)).skip(200).take(500).all(|(a, b)| (a - b).abs() < 0.06));
        }
    }
}
