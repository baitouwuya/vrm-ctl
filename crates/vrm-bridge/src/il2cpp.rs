#![allow(non_snake_case, dead_code)]

use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::{Mutex, OnceLock};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HMODULE;
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

pub type Il2CppDomain = c_void;
pub type Il2CppAssembly = c_void;
pub type Il2CppImage = c_void;
pub type Il2CppClass = c_void;
pub type Il2CppObject = c_void;
pub type Il2CppString = c_void;
pub type Il2CppArray = c_void;
pub type Il2CppType = c_void;
pub type MethodInfo = c_void;
pub type FieldInfo = c_void;
pub type Il2CppThread = c_void;
pub type Il2CppGCHandle = usize;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Color32 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct UnityRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct UnityBounds {
    pub center: Vec3,
    pub extents: Vec3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BitmapSize {
    pub x: i32,
    pub y: i32,
}

pub struct Il2CppApi {
    pub module_base: usize,
    pub domain_get: unsafe extern "C" fn() -> *mut Il2CppDomain,
    pub domain_get_assemblies:
        unsafe extern "C" fn(*mut Il2CppDomain, *mut usize) -> *const *mut Il2CppAssembly,
    pub assembly_get_image: unsafe extern "C" fn(*mut Il2CppAssembly) -> *mut Il2CppImage,
    pub image_get_name: unsafe extern "C" fn(*mut Il2CppImage) -> *const c_char,
    pub image_get_class_count: unsafe extern "C" fn(*mut Il2CppImage) -> usize,
    pub image_get_class: unsafe extern "C" fn(*mut Il2CppImage, usize) -> *mut Il2CppClass,
    pub get_corlib: unsafe extern "C" fn() -> *mut Il2CppImage,
    pub thread_attach: unsafe extern "C" fn(*mut Il2CppDomain) -> *mut Il2CppThread,
    pub thread_current: unsafe extern "C" fn() -> *mut Il2CppThread,

    pub class_from_name:
        unsafe extern "C" fn(*mut Il2CppImage, *const c_char, *const c_char) -> *mut Il2CppClass,
    pub class_from_il2cpp_type: unsafe extern "C" fn(*const Il2CppType) -> *mut Il2CppClass,
    pub class_get_name: unsafe extern "C" fn(*mut Il2CppClass) -> *const c_char,
    pub class_get_namespace: unsafe extern "C" fn(*mut Il2CppClass) -> *const c_char,
    pub class_get_parent: unsafe extern "C" fn(*mut Il2CppClass) -> *mut Il2CppClass,
    pub class_get_nested_types:
        unsafe extern "C" fn(*mut Il2CppClass, *mut *mut c_void) -> *mut Il2CppClass,
    pub class_get_type: unsafe extern "C" fn(*mut Il2CppClass) -> *const Il2CppType,
    pub class_is_valuetype: unsafe extern "C" fn(*mut Il2CppClass) -> bool,
    pub class_is_generic: unsafe extern "C" fn(*mut Il2CppClass) -> bool,
    pub class_is_assignable_from:
        unsafe extern "C" fn(*mut Il2CppClass, *mut Il2CppClass) -> bool,
    pub class_get_rank: unsafe extern "C" fn(*mut Il2CppClass) -> i32,
    pub runtime_class_init: unsafe extern "C" fn(*mut Il2CppClass),

    pub class_get_method_from_name:
        unsafe extern "C" fn(*mut Il2CppClass, *const c_char, i32) -> *const MethodInfo,
    pub class_get_methods:
        unsafe extern "C" fn(*mut Il2CppClass, *mut *mut c_void) -> *const MethodInfo,
    pub method_get_name: unsafe extern "C" fn(*const MethodInfo) -> *const c_char,
    pub method_get_param_count: unsafe extern "C" fn(*const MethodInfo) -> u32,
    pub method_get_param: unsafe extern "C" fn(*const MethodInfo, u32) -> *const Il2CppType,
    pub method_get_return_type: unsafe extern "C" fn(*const MethodInfo) -> *const Il2CppType,
    pub method_is_instance: unsafe extern "C" fn(*const MethodInfo) -> bool,

    pub class_get_field_from_name:
        unsafe extern "C" fn(*mut Il2CppClass, *const c_char) -> *mut FieldInfo,
    pub class_get_fields:
        unsafe extern "C" fn(*mut Il2CppClass, *mut *mut c_void) -> *mut FieldInfo,
    pub field_get_name: unsafe extern "C" fn(*mut FieldInfo) -> *const c_char,
    pub field_get_flags: unsafe extern "C" fn(*mut FieldInfo) -> i32,
    pub field_get_type: unsafe extern "C" fn(*mut FieldInfo) -> *const Il2CppType,
    pub field_get_value: unsafe extern "C" fn(*mut Il2CppObject, *mut FieldInfo, *mut c_void),
    pub field_set_value: unsafe extern "C" fn(*mut Il2CppObject, *mut FieldInfo, *mut c_void),
    pub field_static_get_value: unsafe extern "C" fn(*mut FieldInfo, *mut c_void),
    pub field_static_set_value: unsafe extern "C" fn(*mut FieldInfo, *mut c_void),

    pub object_new: unsafe extern "C" fn(*mut Il2CppClass) -> *mut Il2CppObject,
    pub object_get_class: unsafe extern "C" fn(*mut Il2CppObject) -> *mut Il2CppClass,
    pub object_get_virtual_method:
        unsafe extern "C" fn(*mut Il2CppObject, *const MethodInfo) -> *const MethodInfo,
    pub object_unbox: unsafe extern "C" fn(*mut Il2CppObject) -> *mut c_void,
    pub value_box: unsafe extern "C" fn(*mut Il2CppClass, *mut c_void) -> *mut Il2CppObject,
    pub runtime_invoke: unsafe extern "C" fn(
        *const MethodInfo,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut Il2CppObject,
    ) -> *mut Il2CppObject,

    pub string_new_utf16: unsafe extern "C" fn(*const u16, i32) -> *mut Il2CppString,
    pub string_chars: unsafe extern "C" fn(*mut Il2CppString) -> *const u16,
    pub string_length: unsafe extern "C" fn(*mut Il2CppString) -> i32,

    pub array_new: unsafe extern "C" fn(*mut Il2CppClass, usize) -> *mut Il2CppArray,
    pub array_length: unsafe extern "C" fn(*mut Il2CppArray) -> usize,
    pub array_element_size: unsafe extern "C" fn(*mut Il2CppClass) -> i32,
    pub array_object_header_size: unsafe extern "C" fn() -> u32,

    pub type_get_object: unsafe extern "C" fn(*const Il2CppType) -> *mut Il2CppObject,
    pub type_get_name: unsafe extern "C" fn(*const Il2CppType) -> *mut c_char,
    pub free: unsafe extern "C" fn(*mut c_void),

    pub gchandle_new: unsafe extern "C" fn(*mut Il2CppObject, bool) -> Il2CppGCHandle,
    pub gchandle_get_target: unsafe extern "C" fn(Il2CppGCHandle) -> *mut Il2CppObject,
    pub gchandle_free: unsafe extern "C" fn(Il2CppGCHandle),
    pub resolve_icall: unsafe extern "C" fn(*const c_char) -> *const c_void,

    class_cache: Mutex<HashMap<String, usize>>,
}

unsafe impl Send for Il2CppApi {}
unsafe impl Sync for Il2CppApi {}

static API: OnceLock<Il2CppApi> = OnceLock::new();

pub fn api() -> Result<&'static Il2CppApi> {
    if let Some(a) = API.get() {
        return Ok(a);
    }
    let loaded = unsafe { Il2CppApi::load()? };
    let _ = API.set(loaded);
    API.get().ok_or_else(|| anyhow!("Failed to initialize Il2CppApi"))
}

#[cfg(windows)]
type ModuleHandle = HMODULE;

#[cfg(target_os = "macos")]
type ModuleHandle = *mut c_void;

#[cfg(windows)]
unsafe fn get_proc<T: Copy>(hmod: ModuleHandle, name: &str) -> Result<T> {
    let cstr = CString::new(name)?;
    let addr = GetProcAddress(hmod, cstr.as_ptr() as *const u8)
        .ok_or_else(|| anyhow!("Missing export {name} in GameAssembly.dll"))?;
    Ok(std::mem::transmute_copy(&addr))
}

#[cfg(target_os = "macos")]
mod macos_dyld {
    use std::ffi::{c_char, c_int, c_void, CStr};

    pub const RTLD_NOW: c_int = 0x2;
    pub const RTLD_NOLOAD: c_int = 0x10;

    #[repr(C)]
    pub struct DlInfo {
        pub dli_fname: *const c_char,
        pub dli_fbase: *mut c_void,
        pub dli_sname: *const c_char,
        pub dli_saddr: *mut c_void,
    }

    extern "C" {
        pub fn _dyld_image_count() -> u32;
        pub fn _dyld_get_image_name(image_index: u32) -> *const c_char;
        pub fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        pub fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
    }

    pub fn find_game_assembly_image() -> Option<*const c_char> {
        unsafe {
            let count = _dyld_image_count();
            for i in 0..count {
                let p = _dyld_get_image_name(i);
                if p.is_null() {
                    continue;
                }
                if let Ok(name) = CStr::from_ptr(p).to_str() {
                    if name == "GameAssembly.dylib" || name.ends_with("/GameAssembly.dylib") {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

#[cfg(target_os = "macos")]
pub fn is_game_assembly_loaded() -> bool {
    macos_dyld::find_game_assembly_image().is_some()
}

#[cfg(target_os = "macos")]
unsafe fn get_proc<T: Copy>(hmod: ModuleHandle, name: &str) -> Result<T> {
    let cstr = CString::new(name)?;
    let addr = macos_dyld::dlsym(hmod, cstr.as_ptr());
    if addr.is_null() {
        bail!("Missing export {name} in GameAssembly.dylib");
    }
    Ok(std::mem::transmute_copy(&addr))
}

#[cfg(windows)]
unsafe fn open_game_assembly() -> Result<(ModuleHandle, usize)> {
    let wide: Vec<u16> = "GameAssembly.dll\0".encode_utf16().collect();
    let hmod = GetModuleHandleW(wide.as_ptr());
    if hmod.is_null() {
        bail!("GameAssembly.dll is not loaded yet");
    }
    Ok((hmod, hmod as usize))
}

#[cfg(target_os = "macos")]
unsafe fn open_game_assembly() -> Result<(ModuleHandle, usize)> {
    let Some(img_path) = macos_dyld::find_game_assembly_image() else {
        bail!("GameAssembly.dylib is not loaded yet");
    };
    let hmod = macos_dyld::dlopen(img_path, macos_dyld::RTLD_NOLOAD | macos_dyld::RTLD_NOW);
    if hmod.is_null() {
        bail!("GameAssembly.dylib handle unavailable via RTLD_NOLOAD");
    }
    let sym = macos_dyld::dlsym(hmod, b"il2cpp_domain_get\0".as_ptr() as *const c_char);
    if sym.is_null() {
        bail!("Missing export il2cpp_domain_get in GameAssembly.dylib");
    }
    let mut info = macos_dyld::DlInfo {
        dli_fname: ptr::null(),
        dli_fbase: ptr::null_mut(),
        dli_sname: ptr::null(),
        dli_saddr: ptr::null_mut(),
    };
    if macos_dyld::dladdr(sym as *const c_void, &mut info) == 0 || info.dli_fbase.is_null() {
        bail!("Failed to determine GameAssembly.dylib Mach-O base address via dladdr");
    }
    Ok((hmod, info.dli_fbase as usize))
}

impl Il2CppApi {
    #[cfg(any(windows, target_os = "macos"))]
    pub unsafe fn load() -> Result<Self> {
        let (hmod, module_base) = open_game_assembly()?;
        Ok(Self {
            module_base,
            domain_get: get_proc(hmod, "il2cpp_domain_get")?,
            domain_get_assemblies: get_proc(hmod, "il2cpp_domain_get_assemblies")?,
            assembly_get_image: get_proc(hmod, "il2cpp_assembly_get_image")?,
            image_get_name: get_proc(hmod, "il2cpp_image_get_name")?,
            image_get_class_count: get_proc(hmod, "il2cpp_image_get_class_count")?,
            image_get_class: get_proc(hmod, "il2cpp_image_get_class")?,
            get_corlib: get_proc(hmod, "il2cpp_get_corlib")?,
            thread_attach: get_proc(hmod, "il2cpp_thread_attach")?,
            thread_current: get_proc(hmod, "il2cpp_thread_current")?,

            class_from_name: get_proc(hmod, "il2cpp_class_from_name")?,
            class_from_il2cpp_type: get_proc(hmod, "il2cpp_class_from_il2cpp_type")?,
            class_get_name: get_proc(hmod, "il2cpp_class_get_name")?,
            class_get_namespace: get_proc(hmod, "il2cpp_class_get_namespace")?,
            class_get_parent: get_proc(hmod, "il2cpp_class_get_parent")?,
            class_get_nested_types: get_proc(hmod, "il2cpp_class_get_nested_types")?,
            class_get_type: get_proc(hmod, "il2cpp_class_get_type")?,
            class_is_valuetype: get_proc(hmod, "il2cpp_class_is_valuetype")?,
            class_is_generic: get_proc(hmod, "il2cpp_class_is_generic")?,
            class_is_assignable_from: get_proc(hmod, "il2cpp_class_is_assignable_from")?,
            class_get_rank: get_proc(hmod, "il2cpp_class_get_rank")?,
            runtime_class_init: get_proc(hmod, "il2cpp_runtime_class_init")?,

            class_get_method_from_name: get_proc(hmod, "il2cpp_class_get_method_from_name")?,
            class_get_methods: get_proc(hmod, "il2cpp_class_get_methods")?,
            method_get_name: get_proc(hmod, "il2cpp_method_get_name")?,
            method_get_param_count: get_proc(hmod, "il2cpp_method_get_param_count")?,
            method_get_param: get_proc(hmod, "il2cpp_method_get_param")?,
            method_get_return_type: get_proc(hmod, "il2cpp_method_get_return_type")?,
            method_is_instance: get_proc(hmod, "il2cpp_method_is_instance")?,

            class_get_field_from_name: get_proc(hmod, "il2cpp_class_get_field_from_name")?,
            class_get_fields: get_proc(hmod, "il2cpp_class_get_fields")?,
            field_get_name: get_proc(hmod, "il2cpp_field_get_name")?,
            field_get_flags: get_proc(hmod, "il2cpp_field_get_flags")?,
            field_get_type: get_proc(hmod, "il2cpp_field_get_type")?,
            field_get_value: get_proc(hmod, "il2cpp_field_get_value")?,
            field_set_value: get_proc(hmod, "il2cpp_field_set_value")?,
            field_static_get_value: get_proc(hmod, "il2cpp_field_static_get_value")?,
            field_static_set_value: get_proc(hmod, "il2cpp_field_static_set_value")?,

            object_new: get_proc(hmod, "il2cpp_object_new")?,
            object_get_class: get_proc(hmod, "il2cpp_object_get_class")?,
            object_get_virtual_method: get_proc(hmod, "il2cpp_object_get_virtual_method")?,
            object_unbox: get_proc(hmod, "il2cpp_object_unbox")?,
            value_box: get_proc(hmod, "il2cpp_value_box")?,
            runtime_invoke: get_proc(hmod, "il2cpp_runtime_invoke")?,

            string_new_utf16: get_proc(hmod, "il2cpp_string_new_utf16")?,
            string_chars: get_proc(hmod, "il2cpp_string_chars")?,
            string_length: get_proc(hmod, "il2cpp_string_length")?,

            array_new: get_proc(hmod, "il2cpp_array_new")?,
            array_length: get_proc(hmod, "il2cpp_array_length")?,
            array_element_size: get_proc(hmod, "il2cpp_array_element_size")?,
            array_object_header_size: get_proc(hmod, "il2cpp_array_object_header_size")?,

            type_get_object: get_proc(hmod, "il2cpp_type_get_object")?,
            type_get_name: get_proc(hmod, "il2cpp_type_get_name")?,
            free: get_proc(hmod, "il2cpp_free")?,

            gchandle_new: get_proc(hmod, "il2cpp_gchandle_new")?,
            gchandle_get_target: get_proc(hmod, "il2cpp_gchandle_get_target")?,
            gchandle_free: get_proc(hmod, "il2cpp_gchandle_free")?,
            resolve_icall: get_proc(hmod, "il2cpp_resolve_icall")?,

            class_cache: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub unsafe fn load() -> Result<Self> {
        bail!("Unsupported platform for vrm-bridge IL2CPP loader")
    }

    pub fn ensure_thread_attached(&self) -> Result<()> {
        unsafe {
            let cur = (self.thread_current)();
            if !cur.is_null() {
                return Ok(());
            }
            let dom = (self.domain_get)();
            if dom.is_null() {
                bail!("IL2CPP domain is null");
            }
            let t = (self.thread_attach)(dom);
            if t.is_null() {
                bail!("il2cpp_thread_attach failed");
            }
            Ok(())
        }
    }

    pub fn cstr(&self, p: *const c_char) -> String {
        if p.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() }
    }

    pub fn type_name_of(&self, ty: *const Il2CppType) -> String {
        if ty.is_null() {
            return String::new();
        }
        unsafe {
            let p = (self.type_get_name)(ty);
            if p.is_null() {
                return String::new();
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.free)(p as *mut c_void);
            s
        }
    }

    pub fn class_name(&self, klass: *mut Il2CppClass) -> String {
        if klass.is_null() {
            return String::new();
        }
        unsafe { self.cstr((self.class_get_name)(klass)) }
    }

    pub fn class_full_name(&self, klass: *mut Il2CppClass) -> String {
        if klass.is_null() {
            return String::new();
        }
        unsafe {
            let ns = self.cstr((self.class_get_namespace)(klass));
            let name = self.cstr((self.class_get_name)(klass));
            if ns.is_empty() {
                name
            } else {
                format!("{ns}.{name}")
            }
        }
    }

    pub fn obj_class_name(&self, obj: *mut Il2CppObject) -> String {
        if obj.is_null() {
            return "null".into();
        }
        unsafe { self.class_name((self.object_get_class)(obj)) }
    }

    pub fn obj_full_name(&self, obj: *mut Il2CppObject) -> String {
        if obj.is_null() {
            return "null".into();
        }
        unsafe { self.class_full_name((self.object_get_class)(obj)) }
    }

    pub fn images(&self) -> Result<Vec<(*mut Il2CppImage, String)>> {
        unsafe {
            let dom = (self.domain_get)();
            if dom.is_null() {
                bail!("IL2CPP domain not ready");
            }
            let mut count = 0usize;
            let list = (self.domain_get_assemblies)(dom, &mut count);
            if list.is_null() || count == 0 {
                bail!("No IL2CPP assemblies loaded");
            }
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let asm = *list.add(i);
                if asm.is_null() {
                    continue;
                }
                let img = (self.assembly_get_image)(asm);
                if !img.is_null() {
                    let name = self.cstr((self.image_get_name)(img));
                    out.push((img, name));
                }
            }
            Ok(out)
        }
    }

    /// Resolve a class by optional assembly hint (e.g. "VRoid.Studio" or "") and full namespace.name.
    pub fn find_class(&self, assembly_hint: &str, full_name: &str) -> Result<*mut Il2CppClass> {
        let cache_key = format!("{assembly_hint}::{full_name}");
        if let Ok(guard) = self.class_cache.lock() {
            if let Some(&ptr_val) = guard.get(&cache_key) {
                return Ok(ptr_val as *mut Il2CppClass);
            }
        }

        let (ns, name) = match full_name.rfind('.') {
            Some(pos) => (&full_name[..pos], &full_name[pos + 1..]),
            None => ("", full_name),
        };
        let c_ns = CString::new(ns)?;
        let c_name = CString::new(name)?;

        let matches_hint = |img_name: &str| -> bool {
            if assembly_hint.is_empty() {
                true
            } else {
                let stem = img_name.strip_suffix(".dll").unwrap_or(img_name);
                stem.eq_ignore_ascii_case(assembly_hint) || img_name.eq_ignore_ascii_case(assembly_hint)
            }
        };

        let imgs = self.images()?;
        for pass in 0..2 {
            for &(img, ref img_name) in &imgs {
                if pass == 0 && !matches_hint(img_name) {
                    continue;
                }
                if pass == 1 && matches_hint(img_name) {
                    continue;
                }
                let klass = unsafe { (self.class_from_name)(img, c_ns.as_ptr(), c_name.as_ptr()) };
                if !klass.is_null() {
                    unsafe {
                        if !(self.class_is_generic)(klass) {
                            (self.runtime_class_init)(klass);
                        }
                    }
                    if let Ok(mut guard) = self.class_cache.lock() {
                        guard.insert(cache_key, klass as usize);
                    }
                    return Ok(klass);
                }
            }
            if assembly_hint.is_empty() {
                break;
            }
        }

        bail!("CLASS_NOT_FOUND: {full_name} (hint='{assembly_hint}')")
    }

    pub fn system_type(&self, klass: *mut Il2CppClass) -> Result<*mut Il2CppObject> {
        if klass.is_null() {
            bail!("system_type called with null class");
        }
        unsafe {
            let ty = (self.class_get_type)(klass);
            if ty.is_null() {
                bail!("class_get_type returned null");
            }
            let obj = (self.type_get_object)(ty);
            if obj.is_null() {
                bail!("type_get_object returned null");
            }
            Ok(obj)
        }
    }

    pub fn alloc_object(&self, klass: *mut Il2CppClass) -> Result<*mut Il2CppObject> {
        if klass.is_null() {
            bail!("alloc_object called with null class");
        }
        unsafe {
            (self.runtime_class_init)(klass);
            let obj = (self.object_new)(klass);
            if obj.is_null() {
                bail!("il2cpp_object_new returned null for {}", self.class_full_name(klass));
            }
            Ok(obj)
        }
    }

    pub fn new_string(&self, s: &str) -> *mut Il2CppObject {
        let utf16: Vec<u16> = s.encode_utf16().collect();
        unsafe { (self.string_new_utf16)(utf16.as_ptr(), utf16.len() as i32) as *mut Il2CppObject }
    }

    pub fn read_string(&self, obj: *mut Il2CppObject) -> Option<String> {
        if obj.is_null() {
            return None;
        }
        unsafe {
            let len = (self.string_length)(obj);
            if len <= 0 {
                return Some(String::new());
            }
            let chars = (self.string_chars)(obj);
            if chars.is_null() {
                return None;
            }
            let slice = std::slice::from_raw_parts(chars, len as usize);
            Some(String::from_utf16_lossy(slice))
        }
    }

    pub fn find_field(&self, mut klass: *mut Il2CppClass, field_name: &str) -> Result<*mut FieldInfo> {
        let start_class = klass;
        let cname = CString::new(field_name)?;
        unsafe {
            while !klass.is_null() {
                let f = (self.class_get_field_from_name)(klass, cname.as_ptr());
                if !f.is_null() {
                    return Ok(f);
                }
                klass = (self.class_get_parent)(klass);
            }
        }
        bail!(
            "FIELD_NOT_FOUND: {}.{}",
            self.class_full_name(start_class),
            field_name
        )
    }

    pub fn try_find_field(&self, klass: *mut Il2CppClass, field_name: &str) -> Option<*mut FieldInfo> {
        self.find_field(klass, field_name).ok()
    }

    pub fn list_instance_fields(&self, mut klass: *mut Il2CppClass) -> Vec<(*mut FieldInfo, String)> {
        let mut out = Vec::new();
        unsafe {
            while !klass.is_null() {
                let mut iter: *mut c_void = ptr::null_mut();
                loop {
                    let f = (self.class_get_fields)(klass, &mut iter);
                    if f.is_null() {
                        break;
                    }
                    let flags = (self.field_get_flags)(f);
                    // FIELD_ATTRIBUTE_STATIC = 0x0010
                    if (flags & 0x0010) == 0 {
                        out.push((f, self.cstr((self.field_get_name)(f))));
                    }
                }
                klass = (self.class_get_parent)(klass);
            }
        }
        out
    }

    pub fn get_field_ptr(&self, obj: *mut Il2CppObject, field_name: &str) -> Result<*mut Il2CppObject> {
        if obj.is_null() {
            bail!("Null dereference reading field '{field_name}'");
        }
        unsafe {
            let klass = (self.object_get_class)(obj);
            let f = self.find_field(klass, field_name)?;
            let mut out: *mut Il2CppObject = ptr::null_mut();
            (self.field_get_value)(obj, f, &mut out as *mut _ as *mut c_void);
            Ok(out)
        }
    }

    pub fn set_field_ptr(
        &self,
        obj: *mut Il2CppObject,
        field_name: &str,
        val: *mut Il2CppObject,
    ) -> Result<()> {
        if obj.is_null() {
            bail!("Null dereference setting field '{field_name}'");
        }
        unsafe {
            let klass = (self.object_get_class)(obj);
            let f = self.find_field(klass, field_name)?;
            // Note: for reference-type fields, il2cpp_field_set_value takes the Il2CppObject* directly as void*!
            (self.field_set_value)(obj, f, val as *mut c_void);
            Ok(())
        }
    }

    pub fn get_field_val<T: Copy>(&self, obj: *mut Il2CppObject, field_name: &str) -> Result<T> {
        if obj.is_null() {
            bail!("Null dereference reading value field '{field_name}'");
        }
        unsafe {
            let klass = (self.object_get_class)(obj);
            let f = self.find_field(klass, field_name)?;
            let mut out: T = std::mem::zeroed();
            (self.field_get_value)(obj, f, &mut out as *mut T as *mut c_void);
            Ok(out)
        }
    }

    pub fn set_field_val<T: Copy>(
        &self,
        obj: *mut Il2CppObject,
        field_name: &str,
        val: &T,
    ) -> Result<()> {
        if obj.is_null() {
            bail!("Null dereference writing value field '{field_name}'");
        }
        unsafe {
            let klass = (self.object_get_class)(obj);
            let f = self.find_field(klass, field_name)?;
            (self.field_set_value)(obj, f, val as *const T as *mut c_void);
            Ok(())
        }
    }

    pub fn get_static_val<T: Copy>(&self, klass: *mut Il2CppClass, field_name: &str) -> Result<T> {
        unsafe {
            (self.runtime_class_init)(klass);
            let f = self.find_field(klass, field_name)?;
            let mut out: T = std::mem::zeroed();
            (self.field_static_get_value)(f, &mut out as *mut T as *mut c_void);
            Ok(out)
        }
    }

    pub fn find_method(
        &self,
        mut klass: *mut Il2CppClass,
        method_name: &str,
        arg_count: i32,
    ) -> Result<*const MethodInfo> {
        let start_class = klass;
        let cname = CString::new(method_name)?;
        unsafe {
            while !klass.is_null() {
                if arg_count >= 0 {
                    let m = (self.class_get_method_from_name)(klass, cname.as_ptr(), arg_count);
                    if !m.is_null() {
                        return Ok(m);
                    }
                } else {
                    let mut iter: *mut c_void = ptr::null_mut();
                    loop {
                        let m = (self.class_get_methods)(klass, &mut iter);
                        if m.is_null() {
                            break;
                        }
                        if self.cstr((self.method_get_name)(m)) == method_name {
                            return Ok(m);
                        }
                    }
                }
                klass = (self.class_get_parent)(klass);
            }
        }
        bail!(
            "METHOD_NOT_FOUND: {}::{}(argc={})",
            self.class_full_name(start_class),
            method_name,
            arg_count
        )
    }

    pub fn find_method_by_param_types(
        &self,
        mut klass: *mut Il2CppClass,
        method_name: &str,
        param_type_names: &[&str],
    ) -> Result<*const MethodInfo> {
        let start_class = klass;
        unsafe {
            while !klass.is_null() {
                let mut iter: *mut c_void = ptr::null_mut();
                loop {
                    let m = (self.class_get_methods)(klass, &mut iter);
                    if m.is_null() {
                        break;
                    }
                    if self.cstr((self.method_get_name)(m)) != method_name {
                        continue;
                    }
                    let cnt = (self.method_get_param_count)(m) as usize;
                    if cnt != param_type_names.len() {
                        continue;
                    }
                    let mut ok = true;
                    for (i, &expected) in param_type_names.iter().enumerate() {
                        let pty = (self.method_get_param)(m, i as u32);
                        let actual = self.type_name_of(pty);
                        if actual != expected && !actual.ends_with(expected) {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        return Ok(m);
                    }
                }
                klass = (self.class_get_parent)(klass);
            }
        }
        bail!(
            "OVERLOAD_NOT_FOUND: {}::{}({:?})",
            self.class_full_name(start_class),
            method_name,
            param_type_names
        )
    }

    pub fn has_method(&self, obj: *mut Il2CppObject, method_name: &str, arg_count: i32) -> bool {
        if obj.is_null() {
            return false;
        }
        let klass = unsafe { (self.object_get_class)(obj) };
        self.find_method(klass, method_name, arg_count).is_ok()
    }

    pub fn invoke_raw(
        &self,
        method: *const MethodInfo,
        obj: *mut c_void,
        args: &[*mut c_void],
    ) -> Result<*mut Il2CppObject> {
        if method.is_null() {
            bail!("invoke_raw called with null MethodInfo");
        }
        unsafe {
            let mut exc: *mut Il2CppObject = ptr::null_mut();
            let params_ptr = if args.is_empty() {
                ptr::null_mut()
            } else {
                args.as_ptr() as *mut *mut c_void
            };
            let res = (self.runtime_invoke)(method, obj, params_ptr, &mut exc);
            if !exc.is_null() {
                let msg = self.format_exception(exc);
                let mname = self.cstr((self.method_get_name)(method));
                bail!("MANAGED_EXCEPTION in {mname}: {msg}");
            }
            Ok(res)
        }
    }

    pub fn invoke(
        &self,
        obj: *mut Il2CppObject,
        method_name: &str,
        args: &[*mut c_void],
    ) -> Result<*mut Il2CppObject> {
        if obj.is_null() {
            bail!("Null object when invoking '{method_name}'");
        }
        unsafe {
            let klass = (self.object_get_class)(obj);
            let mut m = self.find_method(klass, method_name, args.len() as i32)?;
            if (self.method_is_instance)(m) && !(self.class_is_valuetype)(klass) {
                let vm = (self.object_get_virtual_method)(obj, m);
                if !vm.is_null() {
                    m = vm;
                }
            }
            let target = if (self.class_is_valuetype)(klass) {
                (self.object_unbox)(obj)
            } else {
                obj
            };
            self.invoke_raw(m, target, args)
        }
    }

    pub fn invoke_static(
        &self,
        klass: *mut Il2CppClass,
        method_name: &str,
        args: &[*mut c_void],
    ) -> Result<*mut Il2CppObject> {
        unsafe {
            (self.runtime_class_init)(klass);
            let m = self.find_method(klass, method_name, args.len() as i32)?;
            self.invoke_raw(m, ptr::null_mut(), args)
        }
    }

    pub fn format_exception(&self, exc: *mut Il2CppObject) -> String {
        if exc.is_null() {
            return String::new();
        }
        unsafe {
            let klass = (self.object_get_class)(exc);
            if let Ok(m) = self.find_method(klass, "ToString", 0) {
                let mut inner_exc: *mut Il2CppObject = ptr::null_mut();
                let s = (self.runtime_invoke)(m, exc, ptr::null_mut(), &mut inner_exc);
                if inner_exc.is_null() && !s.is_null() {
                    if let Some(txt) = self.read_string(s) {
                        return txt;
                    }
                }
            }
            self.class_full_name(klass)
        }
    }

    pub fn unbox<T: Copy>(&self, boxed: *mut Il2CppObject) -> Result<T> {
        if boxed.is_null() {
            bail!("Cannot unbox null Il2CppObject");
        }
        unsafe {
            let p = (self.object_unbox)(boxed) as *const T;
            if p.is_null() {
                bail!("il2cpp_object_unbox returned null");
            }
            Ok(ptr::read_unaligned(p))
        }
    }

    fn resolve_getter_name(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> String {
        if prop_or_getter.starts_with("get_") || self.has_method(obj, prop_or_getter, 0) {
            prop_or_getter.to_string()
        } else {
            format!("get_{prop_or_getter}")
        }
    }

    fn resolve_setter_name(&self, obj: *mut Il2CppObject, prop_or_setter: &str) -> String {
        if prop_or_setter.starts_with("set_") || self.has_method(obj, prop_or_setter, 1) {
            prop_or_setter.to_string()
        } else {
            format!("set_{prop_or_setter}")
        }
    }

    pub fn get_bool(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> Result<bool> {
        let m = self.resolve_getter_name(obj, prop_or_getter);
        let r = self.invoke(obj, &m, &[])?;
        Ok(self.unbox::<u8>(r)? != 0)
    }

    pub fn set_bool(&self, obj: *mut Il2CppObject, prop_or_setter: &str, v: bool) -> Result<()> {
        let m = self.resolve_setter_name(obj, prop_or_setter);
        let mut raw: u8 = if v { 1 } else { 0 };
        self.invoke(obj, &m, &[&mut raw as *mut u8 as *mut c_void])?;
        Ok(())
    }

    pub fn get_i32(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> Result<i32> {
        let m = self.resolve_getter_name(obj, prop_or_getter);
        let r = self.invoke(obj, &m, &[])?;
        self.unbox::<i32>(r)
    }

    pub fn set_i32(&self, obj: *mut Il2CppObject, prop_or_setter: &str, mut v: i32) -> Result<()> {
        let m = self.resolve_setter_name(obj, prop_or_setter);
        self.invoke(obj, &m, &[&mut v as *mut i32 as *mut c_void])?;
        Ok(())
    }

    pub fn get_f32(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> Result<f32> {
        let m = self.resolve_getter_name(obj, prop_or_getter);
        let r = self.invoke(obj, &m, &[])?;
        self.unbox::<f32>(r)
    }

    pub fn set_f32(&self, obj: *mut Il2CppObject, prop_or_setter: &str, mut v: f32) -> Result<()> {
        let m = self.resolve_setter_name(obj, prop_or_setter);
        self.invoke(obj, &m, &[&mut v as *mut f32 as *mut c_void])?;
        Ok(())
    }

    pub fn get_string(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> Result<Option<String>> {
        let m = self.resolve_getter_name(obj, prop_or_getter);
        let r = self.invoke(obj, &m, &[])?;
        Ok(self.read_string(r))
    }

    pub fn get_obj(&self, obj: *mut Il2CppObject, prop_or_getter: &str) -> Result<*mut Il2CppObject> {
        let m = self.resolve_getter_name(obj, prop_or_getter);
        self.invoke(obj, &m, &[])
    }

    pub fn display_label(&self, obj: *mut Il2CppObject, fallback: &str) -> String {
        if obj.is_null() {
            return fallback.to_string();
        }
        for getter in ["get_TranslatedDisplayName", "get_Label", "get_Name"] {
            if self.has_method(obj, getter, 0) {
                if let Ok(Some(s)) = self.get_string(obj, getter) {
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
        }
        fallback.to_string()
    }

    pub fn read_byte_array(&self, arr: *mut Il2CppArray) -> Result<Vec<u8>> {
        if arr.is_null() {
            return Ok(Vec::new());
        }
        unsafe {
            let len = (self.array_length)(arr);
            if len == 0 {
                return Ok(Vec::new());
            }
            let hdr = (self.array_object_header_size)() as usize;
            let data_ptr = (arr as *const u8).add(hdr);
            Ok(std::slice::from_raw_parts(data_ptr, len).to_vec())
        }
    }

    pub fn new_byte_array(&self, bytes: &[u8]) -> Result<*mut Il2CppArray> {
        unsafe {
            let corlib = (self.get_corlib)();
            let byte_cls =
                (self.class_from_name)(corlib, b"System\0".as_ptr() as _, b"Byte\0".as_ptr() as _);
            if byte_cls.is_null() {
                bail!("System.Byte class not found");
            }
            let arr = (self.array_new)(byte_cls, bytes.len());
            if arr.is_null() {
                bail!("Failed to allocate byte[] of len {}", bytes.len());
            }
            if !bytes.is_empty() {
                let hdr = (self.array_object_header_size)() as usize;
                let dst = (arr as *mut u8).add(hdr);
                ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            }
            Ok(arr)
        }
    }

    pub fn read_ref_array(&self, arr: *mut Il2CppArray) -> Vec<*mut Il2CppObject> {
        if arr.is_null() {
            return Vec::new();
        }
        unsafe {
            let len = (self.array_length)(arr);
            let hdr = (self.array_object_header_size)() as usize;
            let ptrs = (arr as *const u8).add(hdr) as *const *mut Il2CppObject;
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                out.push(*ptrs.add(i));
            }
            out
        }
    }

    /// Universal sequence reader: handles T[], ImmutableArray<T>, IList/IReadOnlyList, and IEnumerable.
    pub fn enumerate(&self, collection: *mut Il2CppObject) -> Result<Vec<*mut Il2CppObject>> {
        if collection.is_null() {
            return Ok(Vec::new());
        }
        unsafe {
            let klass = (self.object_get_class)(collection);
            if (self.class_get_rank)(klass) > 0 {
                return Ok(self.read_ref_array(collection));
            }
            // ImmutableArray<T> wraps `T[] array`
            if self.try_find_field(klass, "array").is_some() {
                let arr = self.get_field_ptr(collection, "array")?;
                if arr.is_null() {
                    return Ok(Vec::new());
                }
                if (self.class_get_rank)((self.object_get_class)(arr)) > 0 {
                    return Ok(self.read_ref_array(arr));
                }
            }
            // Indexed collection: get_Count + get_Item(int)
            if self.has_method(collection, "get_Count", 0)
                && self.has_method(collection, "get_Item", 1)
            {
                let count = self.get_i32(collection, "get_Count")?;
                let mut out = Vec::with_capacity(count.max(0) as usize);
                for mut i in 0..count {
                    let item =
                        self.invoke(collection, "get_Item", &[&mut i as *mut i32 as *mut c_void])?;
                    out.push(item);
                }
                return Ok(out);
            }
            // IEnumerable: support both public and explicit C# iterator interface methods!
            let get_enum_name = if self.has_method(collection, "GetEnumerator", 0) {
                "GetEnumerator"
            } else if self.has_method(
                collection,
                "System.Collections.IEnumerable.GetEnumerator",
                0,
            ) {
                "System.Collections.IEnumerable.GetEnumerator"
            } else {
                bail!(
                    "Object {} is not enumerable",
                    self.obj_full_name(collection)
                );
            };
            let enumerator = self.invoke(collection, get_enum_name, &[])?;
            if enumerator.is_null() {
                return Ok(Vec::new());
            }
            let move_next_name = if self.has_method(enumerator, "MoveNext", 0) {
                "MoveNext"
            } else {
                "System.Collections.IEnumerator.MoveNext"
            };
            let get_cur_name = if self.has_method(enumerator, "get_Current", 0) {
                "get_Current"
            } else {
                "System.Collections.IEnumerator.get_Current"
            };
            let mut out = Vec::new();
            let res = (|| -> Result<()> {
                while self.get_bool(enumerator, move_next_name)? {
                    let cur = self.invoke(enumerator, get_cur_name, &[])?;
                    out.push(cur);
                }
                Ok(())
            })();
            if self.has_method(enumerator, "Dispose", 0) {
                let _ = self.invoke(enumerator, "Dispose", &[]);
            } else if self.has_method(enumerator, "System.IDisposable.Dispose", 0) {
                let _ = self.invoke(enumerator, "System.IDisposable.Dispose", &[]);
            }
            res?;
            Ok(out)
        }
    }
}

pub struct GcHandle {
    handle: Il2CppGCHandle,
}

unsafe impl Send for GcHandle {}
unsafe impl Sync for GcHandle {}

impl GcHandle {
    pub fn new(obj: *mut Il2CppObject) -> Result<Self> {
        let a = api()?;
        if obj.is_null() {
            bail!("Cannot create GcHandle for null object");
        }
        let h = unsafe { (a.gchandle_new)(obj, false) };
        if h == 0 {
            bail!("il2cpp_gchandle_new returned 0");
        }
        Ok(Self { handle: h })
    }

    pub fn target(&self) -> *mut Il2CppObject {
        if let Ok(a) = api() {
            unsafe { (a.gchandle_get_target)(self.handle) }
        } else {
            ptr::null_mut()
        }
    }
}

impl Drop for GcHandle {
    fn drop(&mut self) {
        if self.handle != 0 {
            if let Ok(a) = api() {
                unsafe { (a.gchandle_free)(self.handle) };
            }
            self.handle = 0;
        }
    }
}
