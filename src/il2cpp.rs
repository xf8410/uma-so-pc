//! Clean, kernel-safe IL2CPP bridge for Windows x86_64 (`GameAssembly.dll`).
//!
//! All arbitrary heap reads go through `platform::safe_read_*` (`ReadProcessMemory`),
//! eliminating SIGSEGV/ACCESS_VIOLATION risks while keeping IL2CPP metadata lookups fast.

use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::hachimi_api::{self, api, resolve_il2cpp_symbol, to_cstr};
use crate::platform::{
    self, is_valid_user_ptr, json_escape, safe_read_bytes, safe_read_i32, safe_read_ptr,
    safe_read_u8, safe_read_usize,
};

pub const IL2CPP_LIST_ITEMS_PTR_OFF: i32 = 0x10;
pub const IL2CPP_LIST_COUNT_OFF: i32 = 0x18;
pub const IL2CPP_ARRAY_LEN_OFF: usize = 0x18;
pub const IL2CPP_ARRAY_DATA_OFF: usize = 0x20;
pub const IL2CPP_PTR_SIZE: usize = 8;

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static ATTACHED_GUARDS: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn mark_shutting_down() {
    SHUTTING_DOWN.store(true, Ordering::Release);
}

#[inline]
pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::Acquire)
}

#[inline]
pub fn attached_guard_count() -> usize {
    ATTACHED_GUARDS.load(Ordering::Acquire)
}

/// RAII scoped IL2CPP thread attach guard.
///
/// Only attaches if the calling thread is NOT already attached (e.g. background threads)
/// and ALWAYS calls `il2cpp_thread_detach` on drop so `il2cpp_shutdown()` never deadlocks
/// waiting for leaked foreground threads on game exit.
pub struct Il2CppAttachGuard {
    attached_thread: *mut c_void,
}

impl Il2CppAttachGuard {
    pub unsafe fn enter() -> Self {
        if is_shutting_down() {
            return Self {
                attached_thread: ptr::null_mut(),
            };
        }
        let cur_p = resolve_il2cpp_symbol("il2cpp_thread_current");
        let dom_p = resolve_il2cpp_symbol("il2cpp_domain_get");
        let att_p = resolve_il2cpp_symbol("il2cpp_thread_attach");
        if dom_p.is_null() || att_p.is_null() {
            return Self {
                attached_thread: ptr::null_mut(),
            };
        }
        if !cur_p.is_null() {
            let get_cur: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(cur_p);
            if !get_cur().is_null() {
                return Self {
                    attached_thread: ptr::null_mut(),
                };
            }
        }
        let get_dom: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(dom_p);
        let attach: unsafe extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(att_p);
        let dom = get_dom();
        if dom.is_null() {
            return Self {
                attached_thread: ptr::null_mut(),
            };
        }
        let th = attach(dom);
        if !th.is_null() {
            ATTACHED_GUARDS.fetch_add(1, Ordering::AcqRel);
        }
        Self {
            attached_thread: th,
        }
    }
}

impl Drop for Il2CppAttachGuard {
    fn drop(&mut self) {
        if !self.attached_thread.is_null() {
            unsafe {
                let det_p = resolve_il2cpp_symbol("il2cpp_thread_detach");
                if !det_p.is_null() {
                    let detach: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(det_p);
                    detach(self.attached_thread);
                }
            }
            ATTACHED_GUARDS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

pub unsafe fn attach_guard() -> Il2CppAttachGuard {
    Il2CppAttachGuard::enter()
}

pub unsafe fn get_image() -> *const c_void {
    let Some(a) = api() else {
        return ptr::null();
    };
    let Some(f) = a.il2cpp_get_assembly_image_fn else {
        return ptr::null();
    };
    let name = to_cstr("umamusume.dll");
    f(name.as_ptr())
}

pub unsafe fn find_class(image: *const c_void, ns: &str, name: &str) -> *mut c_void {
    if image.is_null() {
        return ptr::null_mut();
    }
    let Some(f) = api().and_then(|a| a.il2cpp_get_class_fn) else {
        return ptr::null_mut();
    };
    let ns_c = to_cstr(ns);
    let name_c = to_cstr(name);
    f(image, ns_c.as_ptr(), name_c.as_ptr())
}

/// Scan `umamusume.dll` image for an exact class short name (works for nested classes too).
pub unsafe fn find_class_exact(image: *const c_void, exact_name: &str) -> *mut c_void {
    if image.is_null() {
        return ptr::null_mut();
    }
    let count_p = resolve_il2cpp_symbol("il2cpp_image_get_class_count");
    let class_p = resolve_il2cpp_symbol("il2cpp_image_get_class");
    let name_p = resolve_il2cpp_symbol("il2cpp_class_get_name");
    if count_p.is_null() || class_p.is_null() || name_p.is_null() {
        return ptr::null_mut();
    }
    let get_count: unsafe extern "C" fn(*const c_void) -> usize = std::mem::transmute(count_p);
    let get_class: unsafe extern "C" fn(*const c_void, usize) -> *mut c_void =
        std::mem::transmute(class_p);
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(name_p);

    let count = get_count(image);
    for i in 0..count {
        let cls = get_class(image, i);
        if cls.is_null() {
            continue;
        }
        let np = get_name(cls);
        if np.is_null() {
            continue;
        }
        if CStr::from_ptr(np).to_string_lossy() == exact_name {
            return cls;
        }
    }
    ptr::null_mut()
}

pub unsafe fn find_class_any(image: *const c_void, name: &str) -> *mut c_void {
    if let Some((ns, short)) = name.rsplit_once('.') {
        let c = find_class(image, ns, short);
        if !c.is_null() {
            return c;
        }
    }
    let c = find_class(image, "Gallop", name);
    if !c.is_null() {
        return c;
    }
    find_class_exact(image, name)
}

/// Find a nested class declared directly inside `parent` by exact short name.
pub unsafe fn find_nested_class(parent: *mut c_void, exact_name: &str) -> *mut c_void {
    if !is_valid_user_ptr(parent) {
        return ptr::null_mut();
    }
    let nested_p = resolve_il2cpp_symbol("il2cpp_class_get_nested_types");
    let name_p = resolve_il2cpp_symbol("il2cpp_class_get_name");
    if nested_p.is_null() || name_p.is_null() {
        return ptr::null_mut();
    }
    let get_nested: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void =
        std::mem::transmute(nested_p);
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(name_p);
    let mut iter: *mut c_void = ptr::null_mut();
    for _ in 0..256 {
        let nested = get_nested(parent, &mut iter);
        if nested.is_null() {
            break;
        }
        let np = get_name(nested);
        if !np.is_null() && CStr::from_ptr(np).to_string_lossy() == exact_name {
            return nested;
        }
    }
    ptr::null_mut()
}

pub unsafe fn get_singleton(class: *mut c_void) -> *mut c_void {
    if class.is_null() {
        return ptr::null_mut();
    }
    let Some(f) = api().and_then(|a| a.il2cpp_get_singleton_like_instance_fn) else {
        return ptr::null_mut();
    };
    f(class)
}

pub unsafe fn get_class_name(klass: *const c_void) -> String {
    if !is_valid_user_ptr(klass) {
        return String::new();
    }
    let name_p = resolve_il2cpp_symbol("il2cpp_class_get_name");
    if name_p.is_null() {
        return String::new();
    }
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(name_p);
    let np = get_name(klass);
    if !is_valid_user_ptr(np) {
        return String::new();
    }
    CStr::from_ptr(np).to_string_lossy().into_owned()
}

/// Safely read the IL2CPP object header (`obj+0x00` -> `Il2CppClass*`) and return its class name.
pub unsafe fn get_obj_class_name(obj: *const c_void) -> String {
    let Some(klass) = safe_read_ptr(obj as usize) else {
        return String::new();
    };
    if !is_valid_user_ptr(klass) {
        return String::new();
    }
    get_class_name(klass)
}

/// Resolve method entry `(methodPointer, MethodInfo*)` matching exact method name & param count.
/// Reads `MethodInfo + 0x00` (`methodPointer`) directly to avoid thunk mismatch.
pub unsafe fn find_method_entry_exact(
    class: *mut c_void,
    method_name: &str,
    param_count: i32,
) -> Option<(usize, *const c_void)> {
    if class.is_null() {
        return None;
    }
    let get_methods_p = resolve_il2cpp_symbol("il2cpp_class_get_methods");
    let get_name_p = resolve_il2cpp_symbol("il2cpp_method_get_name");
    let get_pcnt_p = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
    let get_parent_p = resolve_il2cpp_symbol("il2cpp_class_get_parent");
    if get_methods_p.is_null() || get_name_p.is_null() {
        return None;
    }
    let get_methods: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void =
        std::mem::transmute(get_methods_p);
    let get_name: unsafe extern "C" fn(*const c_void) -> *const c_char =
        std::mem::transmute(get_name_p);
    let get_pcnt: Option<unsafe extern "C" fn(*const c_void) -> u32> = if get_pcnt_p.is_null() {
        None
    } else {
        Some(std::mem::transmute(get_pcnt_p))
    };
    let get_parent: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void> =
        if get_parent_p.is_null() {
            None
        } else {
            Some(std::mem::transmute(get_parent_p))
        };

    let mut cur_cls = class;
    let mut fallback: Option<(usize, *const c_void)> = None;
    for _ in 0..8 {
        if !is_valid_user_ptr(cur_cls) {
            break;
        }
        let mut iter: *mut c_void = ptr::null_mut();
        loop {
            let mi = get_methods(cur_cls, &mut iter);
            if mi.is_null() {
                break;
            }
            let np = get_name(mi);
            if np.is_null() {
                continue;
            }
            if CStr::from_ptr(np).to_string_lossy() != method_name {
                continue;
            }
            let Some(mptr) = safe_read_usize(mi as usize) else {
                continue;
            };
            if mptr < 0x10000 {
                continue;
            }
            if param_count < 0 {
                return Some((mptr, mi));
            }
            if let Some(f) = get_pcnt {
                if f(mi) as i32 == param_count {
                    return Some((mptr, mi));
                }
            } else if fallback.is_none() {
                fallback = Some((mptr, mi));
            }
        }
        cur_cls = match get_parent {
            Some(gp) => gp(cur_cls),
            None => ptr::null_mut(),
        };
    }
    fallback
}

/// Compare Hachimi's `il2cpp_get_method_addr` against `MethodInfo+0`.
pub unsafe fn get_method_addr_hachimi(
    class: *mut c_void,
    method_name: &str,
    param_count: i32,
) -> usize {
    if class.is_null() {
        return 0;
    }
    let Some(f) = api().and_then(|a| a.il2cpp_get_method_addr_fn) else {
        return 0;
    };
    let name_c = to_cstr(method_name);
    f(class, name_c.as_ptr(), param_count) as usize
}

/// Dynamically find a field offset on `class` (walking parent hierarchy).
/// Matches exact names in `candidates`, plus `<Name>k__BackingField` auto-properties.
pub unsafe fn find_field_offset(class: *mut c_void, candidates: &[&str]) -> Option<i32> {
    if !is_valid_user_ptr(class) {
        return None;
    }
    let get_fields_p = resolve_il2cpp_symbol("il2cpp_class_get_fields");
    let get_name_p = resolve_il2cpp_symbol("il2cpp_field_get_name");
    let get_off_p = resolve_il2cpp_symbol("il2cpp_field_get_offset");
    let get_parent_p = resolve_il2cpp_symbol("il2cpp_class_get_parent");
    if get_fields_p.is_null() || get_name_p.is_null() || get_off_p.is_null() {
        return None;
    }
    let get_fields: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void =
        std::mem::transmute(get_fields_p);
    let get_name: unsafe extern "C" fn(*mut c_void) -> *const c_char =
        std::mem::transmute(get_name_p);
    let get_off: unsafe extern "C" fn(*mut c_void) -> usize = std::mem::transmute(get_off_p);
    let get_parent: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void> =
        if get_parent_p.is_null() {
            None
        } else {
            Some(std::mem::transmute(get_parent_p))
        };

    let mut cur = class;
    for _ in 0..8 {
        if !is_valid_user_ptr(cur) {
            break;
        }
        let mut iter: *mut c_void = ptr::null_mut();
        loop {
            let fld = get_fields(cur, &mut iter);
            if fld.is_null() {
                break;
            }
            let np = get_name(fld);
            if np.is_null() {
                continue;
            }
            let fname = CStr::from_ptr(np).to_string_lossy();
            for &want in candidates {
                if fname == want
                    || fname == format!("<{want}>k__BackingField")
                    || fname.eq_ignore_ascii_case(want)
                {
                    let off = get_off(fld);
                    if off > 0 && off < 0x10000 {
                        return Some(off as i32);
                    }
                }
            }
        }
        cur = match get_parent {
            Some(gp) => gp(cur),
            None => ptr::null_mut(),
        };
    }
    None
}

/// Safe fallback: invoke a 0-arg reference-returning getter via `il2cpp_runtime_invoke`.
pub unsafe fn call_getter_ref(
    class: *mut c_void,
    obj: *mut c_void,
    getter_name: &str,
) -> *mut c_void {
    if is_shutting_down() || !is_valid_user_ptr(class) || !is_valid_user_ptr(obj) {
        return ptr::null_mut();
    }
    let Some((_, mi)) = find_method_entry_exact(class, getter_name, 0) else {
        return ptr::null_mut();
    };
    let inv_p = resolve_il2cpp_symbol("il2cpp_runtime_invoke");
    if inv_p.is_null() {
        return ptr::null_mut();
    }
    let _guard = attach_guard();
    let invoke: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> *mut c_void = std::mem::transmute(inv_p);
    let mut exc: *mut c_void = ptr::null_mut();
    let res = invoke(mi, obj, ptr::null_mut(), &mut exc);
    if !exc.is_null() {
        return ptr::null_mut();
    }
    res
}

// =========================================================================
// Kernel-safe direct IL2CPP memory readers
// =========================================================================

#[inline]
pub fn read_ptr_at(obj: *const c_void, off: i32) -> *mut c_void {
    if !is_valid_user_ptr(obj) || off < 0 {
        return ptr::null_mut();
    }
    safe_read_ptr((obj as usize).wrapping_add(off as usize)).unwrap_or(ptr::null_mut())
}

#[inline]
pub fn read_int_at(obj: *const c_void, off: i32) -> i32 {
    if !is_valid_user_ptr(obj) || off < 0 {
        return -1;
    }
    safe_read_i32((obj as usize).wrapping_add(off as usize)).unwrap_or(-1)
}

/// Decode CodeStage ACTk `ObscuredInt` (20 bytes: `+0 key:i32`, `+4 hidden:i32` -> `hidden ^ key`).
#[inline]
pub fn read_obscured_int_at(obj: *const c_void, off: i32) -> i32 {
    if !is_valid_user_ptr(obj) || off < 0 {
        return -1;
    }
    let addr = (obj as usize).wrapping_add(off as usize);
    let mut buf = [0u8; 8];
    if !safe_read_bytes(addr, &mut buf) {
        return -1;
    }
    let key = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let hidden = i32::from_ne_bytes([buf[4], buf[5], buf[6], buf[7]]);
    hidden ^ key
}

/// Decode CodeStage ACTk `ObscuredBool` (12 bytes: `+0 key:u8`, `+4 hidden:i32`; 181=false, 213=true).
#[inline]
pub fn read_obscured_bool_at(obj: *const c_void, off: i32) -> bool {
    if !is_valid_user_ptr(obj) || off < 0 {
        return false;
    }
    let addr = (obj as usize).wrapping_add(off as usize);
    let Some(key) = safe_read_u8(addr) else {
        return false;
    };
    let Some(hidden) = safe_read_i32(addr + 4) else {
        return false;
    };
    let dec = hidden ^ (key as i32);
    dec != 181 && dec != 0
}

#[inline]
pub fn seq_len(arr: *const c_void) -> usize {
    if !is_valid_user_ptr(arr) {
        return 0;
    }
    safe_read_usize((arr as usize) + IL2CPP_ARRAY_LEN_OFF).unwrap_or(0)
}

#[inline]
pub fn seq_item(arr: *const c_void, idx: usize) -> *mut c_void {
    if !is_valid_user_ptr(arr) {
        return ptr::null_mut();
    }
    safe_read_ptr((arr as usize) + IL2CPP_ARRAY_DATA_OFF + idx * IL2CPP_PTR_SIZE)
        .unwrap_or(ptr::null_mut())
}

/// Read an inline `ObscuredInt[]` array (each element is 20 bytes inline at `+0x20 + i*20`).
pub fn read_inline_obscured_int_array(arr: *const c_void) -> Vec<i32> {
    if !is_valid_user_ptr(arr) {
        return Vec::new();
    }
    let len = seq_len(arr);
    if len == 0 || len > 128 {
        return Vec::new();
    }
    let mut raw = vec![0u8; len * 20];
    if !safe_read_bytes((arr as usize) + IL2CPP_ARRAY_DATA_OFF, &mut raw) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let base = i * 20;
        let key = i32::from_ne_bytes([raw[base], raw[base + 1], raw[base + 2], raw[base + 3]]);
        let hidden = i32::from_ne_bytes([
            raw[base + 4],
            raw[base + 5],
            raw[base + 6],
            raw[base + 7],
        ]);
        out.push(hidden ^ key);
    }
    out
}

/// Read a reference sequence (`T[]`, `List<T>`, or `ReadOnlyCollection<T>`).
pub unsafe fn read_il2cpp_ref_seq(obj: *const c_void, max_n: usize) -> Vec<*mut c_void> {
    let mut out = Vec::new();
    if !is_valid_user_ptr(obj) {
        return out;
    }
    let mut cur = obj;
    for _ in 0..2 {
        let cname = get_obj_class_name(cur);
        if cname.is_empty() {
            return out;
        }
        if cname.contains("ReadOnlyCollection") {
            let inner = read_ptr_at(cur, 0x10);
            if !is_valid_user_ptr(inner) {
                return out;
            }
            cur = inner;
            continue;
        }
        if cname.contains("List") {
            let items = read_ptr_at(cur, IL2CPP_LIST_ITEMS_PTR_OFF);
            let cnt = read_int_at(cur, IL2CPP_LIST_COUNT_OFF);
            if cnt <= 0 || (cnt as usize) > max_n || !is_valid_user_ptr(items) {
                return out;
            }
            for i in 0..(cnt as usize) {
                let p = seq_item(items, i);
                if is_valid_user_ptr(p) {
                    out.push(p);
                }
            }
            return out;
        }
        let n = seq_len(cur);
        if n == 0 || n > max_n {
            return out;
        }
        for i in 0..n {
            let p = seq_item(cur, i);
            if is_valid_user_ptr(p) {
                out.push(p);
            }
        }
        return out;
    }
    out
}

/// Dump a class's fields (name + offset) and methods (name + param_count + entry addr) as JSON.
pub unsafe fn dump_class_json(query_name: &str) -> String {
    if is_shutting_down() {
        return r#"{"ok":false,"error":"shutting_down"}"#.to_string();
    }
    let image = get_image();
    if image.is_null() {
        return r#"{"ok":false,"error":"image_null"}"#.to_string();
    }
    let cls = find_class_any(image, query_name);
    if cls.is_null() {
        return format!(
            r#"{{"ok":false,"error":"class_not_found","query":"{}"}}"#,
            json_escape(query_name)
        );
    }

    let get_fields_p = resolve_il2cpp_symbol("il2cpp_class_get_fields");
    let get_fname_p = resolve_il2cpp_symbol("il2cpp_field_get_name");
    let get_foff_p = resolve_il2cpp_symbol("il2cpp_field_get_offset");
    let get_methods_p = resolve_il2cpp_symbol("il2cpp_class_get_methods");
    let get_mname_p = resolve_il2cpp_symbol("il2cpp_method_get_name");
    let get_mpcnt_p = resolve_il2cpp_symbol("il2cpp_method_get_param_count");
    let get_ns_p = resolve_il2cpp_symbol("il2cpp_class_get_namespace");

    let ns = if !get_ns_p.is_null() {
        let f: unsafe extern "C" fn(*const c_void) -> *const c_char = std::mem::transmute(get_ns_p);
        let p = f(cls);
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    } else {
        String::new()
    };

    let mut fields_json = Vec::new();
    if !get_fields_p.is_null() && !get_fname_p.is_null() && !get_foff_p.is_null() {
        let get_fields: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *mut c_void =
            std::mem::transmute(get_fields_p);
        let get_fname: unsafe extern "C" fn(*mut c_void) -> *const c_char =
            std::mem::transmute(get_fname_p);
        let get_foff: unsafe extern "C" fn(*mut c_void) -> usize = std::mem::transmute(get_foff_p);
        let mut iter: *mut c_void = ptr::null_mut();
        loop {
            let fld = get_fields(cls, &mut iter);
            if fld.is_null() {
                break;
            }
            let np = get_fname(fld);
            let name = if np.is_null() {
                "?".to_string()
            } else {
                CStr::from_ptr(np).to_string_lossy().into_owned()
            };
            let off = get_foff(fld);
            fields_json.push(format!(
                r#"{{"name":"{}","offset":{},"hex":"0x{:x}"}}"#,
                json_escape(&name),
                off,
                off
            ));
        }
    }

    let mut methods_json = Vec::new();
    if !get_methods_p.is_null() && !get_mname_p.is_null() {
        let get_methods: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> *const c_void =
            std::mem::transmute(get_methods_p);
        let get_mname: unsafe extern "C" fn(*const c_void) -> *const c_char =
            std::mem::transmute(get_mname_p);
        let get_mpcnt: Option<unsafe extern "C" fn(*const c_void) -> u32> = if get_mpcnt_p.is_null()
        {
            None
        } else {
            Some(std::mem::transmute(get_mpcnt_p))
        };
        let mut iter: *mut c_void = ptr::null_mut();
        loop {
            let mi = get_methods(cls, &mut iter);
            if mi.is_null() {
                break;
            }
            let np = get_mname(mi);
            let name = if np.is_null() {
                "?".to_string()
            } else {
                CStr::from_ptr(np).to_string_lossy().into_owned()
            };
            let mptr = safe_read_usize(mi as usize).unwrap_or(0);
            let pcnt = get_mpcnt.map(|f| f(mi) as i32).unwrap_or(-1);
            methods_json.push(format!(
                r#"{{"name":"{}","params":{},"addr":"0x{:x}"}}"#,
                json_escape(&name),
                pcnt,
                mptr
            ));
        }
    }

    let singleton = get_singleton(cls);
    let _ = hachimi_api::api();
    let _ = platform::now_ms();
    format!(
        r#"{{"ok":true,"namespace":"{}","class":"{}","singleton":"0x{:x}","field_count":{},"method_count":{},"fields":[{}],"methods":[{}]}}"#,
        json_escape(&ns),
        json_escape(&get_class_name(cls)),
        singleton as usize,
        fields_json.len(),
        methods_json.len(),
        fields_json.join(","),
        methods_json.join(",")
    )
}
