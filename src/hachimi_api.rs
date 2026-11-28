//! Hachimi Edge Plugin API bindings supporting BOTH:
//! - Plugin API v3 (`hachimi_init_v3` dynamic `get_api` symbol lookup — preferred by Hachimi Edge v3+)
//! - Plugin API v2 (`hachimi_init` official `#[repr(C)] Vtable` from https://hachimi.noccu.art/zh-cn/docs/plugins/development)

use std::ffi::{c_char, c_void, CString};
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

use crate::platform;

#[repr(i32)]
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum InitResult {
    Error = 0,
    Ok = 1,
}

/// Official Hachimi Edge Plugin API v2 Vtable (layout matches hachimi.noccu.art/zh-cn/docs/plugins/development).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vtable {
    pub hachimi_instance: unsafe extern "C" fn() -> *const c_void,
    pub hachimi_get_interceptor: unsafe extern "C" fn(this: *const c_void) -> *const c_void,

    pub interceptor_hook: unsafe extern "C" fn(
        this: *const c_void,
        orig_addr: *mut c_void,
        hook_addr: *mut c_void,
    ) -> *mut c_void,
    pub interceptor_hook_vtable: unsafe extern "C" fn(
        this: *const c_void,
        vtable: *mut *mut c_void,
        vtable_index: usize,
        hook_addr: *mut c_void,
    ) -> *mut c_void,
    pub interceptor_get_trampoline_addr:
        unsafe extern "C" fn(this: *const c_void, hook_addr: *mut c_void) -> *mut c_void,
    pub interceptor_unhook:
        unsafe extern "C" fn(this: *const c_void, hook_addr: *mut c_void) -> *mut c_void,

    pub il2cpp_resolve_symbol: unsafe extern "C" fn(name: *const c_char) -> *mut c_void,
    pub il2cpp_get_assembly_image:
        unsafe extern "C" fn(assembly_name: *const c_char) -> *const c_void,
    pub il2cpp_get_class: unsafe extern "C" fn(
        image: *const c_void,
        namespace: *const c_char,
        class_name: *const c_char,
    ) -> *mut c_void,
    pub il2cpp_get_method: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        args_count: i32,
    ) -> *const c_void,
    pub il2cpp_get_method_overload: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        params: *const c_void,
        param_count: usize,
    ) -> *const c_void,
    pub il2cpp_get_method_addr: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        args_count: i32,
    ) -> *mut c_void,
    pub il2cpp_get_method_overload_addr: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        params: *const c_void,
        param_count: usize,
    ) -> *mut c_void,
    pub il2cpp_get_method_cached: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        args_count: i32,
    ) -> *const c_void,
    pub il2cpp_get_method_addr_cached: unsafe extern "C" fn(
        class: *mut c_void,
        name: *const c_char,
        args_count: i32,
    ) -> *mut c_void,
    pub il2cpp_find_nested_class:
        unsafe extern "C" fn(class: *mut c_void, name: *const c_char) -> *mut c_void,
    pub il2cpp_get_field_from_name:
        unsafe extern "C" fn(class: *mut c_void, name: *const c_char) -> *mut c_void,
    pub il2cpp_get_field_value: unsafe extern "C" fn(
        obj: *mut c_void,
        field: *mut c_void,
        out_value: *mut c_void,
    ),
    pub il2cpp_set_field_value: unsafe extern "C" fn(
        obj: *mut c_void,
        field: *mut c_void,
        value: *const c_void,
    ),
    pub il2cpp_get_static_field_value:
        unsafe extern "C" fn(field: *mut c_void, out_value: *mut c_void),
    pub il2cpp_set_static_field_value:
        unsafe extern "C" fn(field: *mut c_void, value: *const c_void),
    pub il2cpp_unbox: unsafe extern "C" fn(obj: *mut c_void) -> *mut c_void,
    pub il2cpp_get_main_thread: unsafe extern "C" fn() -> *mut c_void,
    pub il2cpp_get_attached_threads:
        unsafe extern "C" fn(out_size: *mut usize) -> *mut *mut c_void,
    pub il2cpp_schedule_on_thread:
        unsafe extern "C" fn(thread: *mut c_void, callback: unsafe extern "C" fn()),
    pub il2cpp_create_array:
        unsafe extern "C" fn(element_type: *mut c_void, length: usize) -> *mut c_void,
    pub il2cpp_get_singleton_like_instance:
        unsafe extern "C" fn(class: *mut c_void) -> *mut c_void,

    pub log: unsafe extern "C" fn(level: i32, target: *const c_char, message: *const c_char),
    pub gui_register_menu_item: unsafe extern "C" fn(
        label: *const c_char,
        callback: Option<extern "C" fn(*mut c_void)>,
        userdata: *mut c_void,
    ) -> bool,
    pub gui_register_menu_section: unsafe extern "C" fn(
        callback: Option<extern "C" fn(*mut c_void, *mut c_void)>,
        userdata: *mut c_void,
    ) -> bool,
    pub gui_show_notification: unsafe extern "C" fn(message: *const c_char) -> bool,
    pub gui_ui_heading: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    pub gui_ui_label: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    pub gui_ui_small: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    pub gui_ui_separator: unsafe extern "C" fn(ui: *mut c_void) -> bool,
    pub gui_ui_button: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    pub gui_ui_small_button: unsafe extern "C" fn(ui: *mut c_void, text: *const c_char) -> bool,
    pub gui_ui_checkbox:
        unsafe extern "C" fn(ui: *mut c_void, text: *const c_char, value: *mut bool) -> bool,
    pub gui_ui_text_edit_singleline: unsafe extern "C" fn(
        ui: *mut c_void,
        buffer: *mut c_char,
        buffer_len: usize,
    ) -> bool,
    pub gui_ui_horizontal: unsafe extern "C" fn(
        ui: *mut c_void,
        callback: Option<extern "C" fn(*mut c_void, *mut c_void)>,
        userdata: *mut c_void,
    ) -> bool,
    pub gui_ui_grid: unsafe extern "C" fn(
        ui: *mut c_void,
        id: *const c_char,
        columns: usize,
        spacing_x: f32,
        spacing_y: f32,
        callback: Option<extern "C" fn(*mut c_void, *mut c_void)>,
        userdata: *mut c_void,
    ) -> bool,
    pub gui_ui_end_row: unsafe extern "C" fn(ui: *mut c_void) -> bool,
    pub gui_ui_colored_label: unsafe extern "C" fn(
        ui: *mut c_void,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
        text: *const c_char,
    ) -> bool,
    pub gui_register_menu_item_icon: unsafe extern "C" fn(
        label: *const c_char,
        icon_uri: *const c_char,
        icon_ptr: *const u8,
        icon_len: usize,
    ) -> bool,
    pub gui_register_menu_section_with_icon: unsafe extern "C" fn(
        title: *const c_char,
        icon_uri: *const c_char,
        icon_ptr: *const u8,
        icon_len: usize,
        callback: Option<extern "C" fn(*mut c_void, *mut c_void)>,
        userdata: *mut c_void,
    ) -> bool,

    pub android_dex_load: unsafe extern "C" fn(
        dex_ptr: *const u8,
        dex_len: usize,
        class_name: *const c_char,
    ) -> u64,
    pub android_dex_unload: unsafe extern "C" fn(handle: u64) -> bool,
    pub android_dex_call_static_noargs:
        unsafe extern "C" fn(handle: u64, method: *const c_char, sig: *const c_char) -> bool,
    pub android_dex_call_static_string: unsafe extern "C" fn(
        handle: u64,
        method: *const c_char,
        sig: *const c_char,
        arg: *const c_char,
    ) -> bool,
}

#[allow(dead_code)]
pub struct HachimiApi {
    pub abi_mode: &'static str,
    pub api_version: i32,
    pub interceptor: usize,

    pub log_fn: Option<unsafe extern "C" fn(i32, *const c_char, *const c_char)>,
    pub hachimi_instance_fn: Option<unsafe extern "C" fn() -> *const c_void>,
    pub hachimi_get_interceptor_fn: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    pub hachimi_register_on_game_initialized_fn:
        Option<unsafe extern "C" fn(Option<extern "C" fn(*mut c_void)>, *mut c_void) -> bool>,

    pub interceptor_hook_fn: Option<
        unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) -> *mut c_void,
    >,
    pub interceptor_get_trampoline_addr_fn:
        Option<unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void>,
    pub interceptor_unhook_fn:
        Option<unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void>,

    pub il2cpp_resolve_symbol_fn: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    pub il2cpp_get_assembly_image_fn: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
    pub il2cpp_get_class_fn:
        Option<unsafe extern "C" fn(*const c_void, *const c_char, *const c_char) -> *mut c_void>,
    pub il2cpp_get_method_addr_fn:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, i32) -> *mut c_void>,
    pub il2cpp_get_field_from_name_fn:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    pub il2cpp_get_field_value_fn:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>,
    pub il2cpp_get_singleton_like_instance_fn:
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub il2cpp_string_chars_fn: Option<unsafe extern "C" fn(*const c_void) -> *mut u16>,
    pub il2cpp_string_length_fn: Option<unsafe extern "C" fn(*const c_void) -> i32>,

    pub gui_show_notification_fn: Option<unsafe extern "C" fn(*const c_char) -> bool>,
    pub gui_register_menu_item_fn: Option<
        unsafe extern "C" fn(
            *const c_char,
            Option<extern "C" fn(*mut c_void)>,
            *mut c_void,
        ) -> bool,
    >,
    pub gui_register_menu_section_fn: Option<
        unsafe extern "C" fn(Option<extern "C" fn(*mut c_void, *mut c_void)>, *mut c_void) -> bool,
    >,
    pub gui_ui_heading_fn: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    pub gui_ui_label_fn: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    pub gui_ui_small_fn: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    pub gui_ui_colored_label_fn:
        Option<unsafe extern "C" fn(*mut c_void, u8, u8, u8, u8, *const c_char) -> bool>,
    pub gui_ui_separator_fn: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub gui_ui_button_fn: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    pub gui_ui_small_button_fn: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    pub gui_ui_checkbox_fn:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, *mut bool) -> bool>,
}

// Function pointers and immutable Hachimi interceptor handle are process-global and thread-safe.
unsafe impl Sync for HachimiApi {}
unsafe impl Send for HachimiApi {}

static API: OnceLock<HachimiApi> = OnceLock::new();

pub fn api() -> Option<&'static HachimiApi> {
    API.get()
}

pub fn to_cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', " ")).unwrap())
}

pub unsafe fn init_from_v3(
    get_api: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    version: i32,
) -> &'static HachimiApi {
    macro_rules! try_api {
        ($name:expr, $ty:ty) => {{
            let cname = to_cstr($name);
            let p = get_api(cname.as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, $ty>(p))
            }
        }};
    }

    let hachimi_instance_fn = try_api!("hachimi_instance", unsafe extern "C" fn() -> *const c_void);
    let hachimi_get_interceptor_fn = try_api!(
        "hachimi_get_interceptor",
        unsafe extern "C" fn(*const c_void) -> *const c_void
    );
    let interceptor = match (hachimi_instance_fn, hachimi_get_interceptor_fn) {
        (Some(inst_fn), Some(get_ic_fn)) => {
            let inst = inst_fn();
            if inst.is_null() {
                0
            } else {
                get_ic_fn(inst) as usize
            }
        }
        _ => 0,
    };

    let built = HachimiApi {
        abi_mode: "v3",
        api_version: version,
        interceptor,
        log_fn: try_api!(
            "log",
            unsafe extern "C" fn(i32, *const c_char, *const c_char)
        ),
        hachimi_instance_fn,
        hachimi_get_interceptor_fn,
        hachimi_register_on_game_initialized_fn: try_api!(
            "hachimi_register_on_game_initialized",
            unsafe extern "C" fn(Option<extern "C" fn(*mut c_void)>, *mut c_void) -> bool
        ),
        interceptor_hook_fn: try_api!(
            "interceptor_hook",
            unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) -> *mut c_void
        ),
        interceptor_get_trampoline_addr_fn: try_api!(
            "interceptor_get_trampoline_addr",
            unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void
        ),
        interceptor_unhook_fn: try_api!(
            "interceptor_unhook",
            unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void
        ),
        il2cpp_resolve_symbol_fn: try_api!(
            "il2cpp_resolve_symbol",
            unsafe extern "C" fn(*const c_char) -> *mut c_void
        ),
        il2cpp_get_assembly_image_fn: try_api!(
            "il2cpp_get_assembly_image",
            unsafe extern "C" fn(*const c_char) -> *const c_void
        ),
        il2cpp_get_class_fn: try_api!(
            "il2cpp_get_class",
            unsafe extern "C" fn(*const c_void, *const c_char, *const c_char) -> *mut c_void
        ),
        il2cpp_get_method_addr_fn: try_api!(
            "il2cpp_get_method_addr",
            unsafe extern "C" fn(*mut c_void, *const c_char, i32) -> *mut c_void
        ),
        il2cpp_get_field_from_name_fn: try_api!(
            "il2cpp_get_field_from_name",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void
        ),
        il2cpp_get_field_value_fn: try_api!(
            "il2cpp_get_field_value",
            unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)
        ),
        il2cpp_get_singleton_like_instance_fn: try_api!(
            "il2cpp_get_singleton_like_instance",
            unsafe extern "C" fn(*mut c_void) -> *mut c_void
        ),
        il2cpp_string_chars_fn: try_api!(
            "il2cpp_string_chars",
            unsafe extern "C" fn(*const c_void) -> *mut u16
        ),
        il2cpp_string_length_fn: try_api!(
            "il2cpp_string_length",
            unsafe extern "C" fn(*const c_void) -> i32
        ),
        gui_show_notification_fn: try_api!(
            "gui_show_notification",
            unsafe extern "C" fn(*const c_char) -> bool
        ),
        gui_register_menu_item_fn: try_api!(
            "gui_register_menu_item",
            unsafe extern "C" fn(
                *const c_char,
                Option<extern "C" fn(*mut c_void)>,
                *mut c_void,
            ) -> bool
        ),
        gui_register_menu_section_fn: try_api!(
            "gui_register_menu_section",
            unsafe extern "C" fn(
                Option<extern "C" fn(*mut c_void, *mut c_void)>,
                *mut c_void,
            ) -> bool
        ),
        gui_ui_heading_fn: try_api!(
            "gui_ui_heading",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
        ),
        gui_ui_label_fn: try_api!(
            "gui_ui_label",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
        ),
        gui_ui_small_fn: try_api!(
            "gui_ui_small",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
        ),
        gui_ui_colored_label_fn: try_api!(
            "gui_ui_colored_label",
            unsafe extern "C" fn(*mut c_void, u8, u8, u8, u8, *const c_char) -> bool
        ),
        gui_ui_separator_fn: try_api!(
            "gui_ui_separator",
            unsafe extern "C" fn(*mut c_void) -> bool
        ),
        gui_ui_button_fn: try_api!(
            "gui_ui_button",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
        ),
        gui_ui_small_button_fn: try_api!(
            "gui_ui_small_button",
            unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
        ),
        gui_ui_checkbox_fn: try_api!(
            "gui_ui_checkbox",
            unsafe extern "C" fn(*mut c_void, *const c_char, *mut bool) -> bool
        ),
    };

    API.get_or_init(|| built)
}

pub unsafe fn init_from_v2(vtable: &Vtable, version: i32) -> &'static HachimiApi {
    let inst = (vtable.hachimi_instance)();
    let interceptor = if inst.is_null() {
        0
    } else {
        (vtable.hachimi_get_interceptor)(inst) as usize
    };

    let built = HachimiApi {
        abi_mode: "v2",
        api_version: version,
        interceptor,
        log_fn: Some(vtable.log),
        hachimi_instance_fn: Some(vtable.hachimi_instance),
        hachimi_get_interceptor_fn: Some(vtable.hachimi_get_interceptor),
        hachimi_register_on_game_initialized_fn: None,
        interceptor_hook_fn: Some(vtable.interceptor_hook),
        interceptor_get_trampoline_addr_fn: Some(vtable.interceptor_get_trampoline_addr),
        interceptor_unhook_fn: Some(vtable.interceptor_unhook),
        il2cpp_resolve_symbol_fn: Some(vtable.il2cpp_resolve_symbol),
        il2cpp_get_assembly_image_fn: Some(vtable.il2cpp_get_assembly_image),
        il2cpp_get_class_fn: Some(vtable.il2cpp_get_class),
        il2cpp_get_method_addr_fn: Some(vtable.il2cpp_get_method_addr),
        il2cpp_get_field_from_name_fn: Some(vtable.il2cpp_get_field_from_name),
        il2cpp_get_field_value_fn: Some(vtable.il2cpp_get_field_value),
        il2cpp_get_singleton_like_instance_fn: Some(vtable.il2cpp_get_singleton_like_instance),
        il2cpp_string_chars_fn: None,
        il2cpp_string_length_fn: None,
        gui_show_notification_fn: Some(vtable.gui_show_notification),
        gui_register_menu_item_fn: Some(vtable.gui_register_menu_item),
        gui_register_menu_section_fn: Some(vtable.gui_register_menu_section),
        gui_ui_heading_fn: Some(vtable.gui_ui_heading),
        gui_ui_label_fn: Some(vtable.gui_ui_label),
        gui_ui_small_fn: Some(vtable.gui_ui_small),
        gui_ui_colored_label_fn: Some(vtable.gui_ui_colored_label),
        gui_ui_separator_fn: Some(vtable.gui_ui_separator),
        gui_ui_button_fn: Some(vtable.gui_ui_button),
        gui_ui_small_button_fn: Some(vtable.gui_ui_small_button),
        gui_ui_checkbox_fn: Some(vtable.gui_ui_checkbox),
    };

    API.get_or_init(|| built)
}

pub fn ura_log(level: i32, msg: &str) {
    platform::file_log(level, msg);
    if let Some(a) = api() {
        if let Some(f) = a.log_fn {
            let tag = to_cstr("URA-PC");
            let text = to_cstr(msg);
            unsafe { f(level, tag.as_ptr(), text.as_ptr()) };
        }
    }
}

pub fn notify(msg: &str) {
    if let Some(a) = api() {
        if let Some(f) = a.gui_show_notification_fn {
            let text = to_cstr(msg);
            unsafe {
                let _ = f(text.as_ptr());
            }
        }
    }
}

pub fn interceptor_hook(target_addr: usize, hook_addr: usize) -> bool {
    let Some(a) = api() else {
        return false;
    };
    if a.interceptor == 0 || target_addr == 0 || hook_addr == 0 {
        return false;
    }
    let Some(f) = a.interceptor_hook_fn else {
        return false;
    };
    let ret = unsafe {
        f(
            a.interceptor as *const c_void,
            target_addr as *mut c_void,
            hook_addr as *mut c_void,
        )
    };
    !ret.is_null()
}

pub fn interceptor_get_trampoline(hook_addr: usize) -> usize {
    let Some(a) = api() else {
        return 0;
    };
    if a.interceptor == 0 || hook_addr == 0 {
        return 0;
    }
    let Some(f) = a.interceptor_get_trampoline_addr_fn else {
        return 0;
    };
    unsafe { f(a.interceptor as *const c_void, hook_addr as *mut c_void) as usize }
}

/// Resolve an IL2CPP export via Hachimi first, then fall back to `GameAssembly.dll` directly.
pub fn resolve_il2cpp_symbol(name: &str) -> *mut c_void {
    let cname = to_cstr(name);
    if let Some(a) = api() {
        if let Some(f) = a.il2cpp_resolve_symbol_fn {
            let p = unsafe { f(cname.as_ptr()) };
            if !p.is_null() {
                return p;
            }
        }
    }
    unsafe {
        let ga = GetModuleHandleA(b"GameAssembly.dll\0".as_ptr());
        if ga.is_null() {
            return ptr::null_mut();
        }
        match GetProcAddress(ga, cname.as_ptr() as *const u8) {
            Some(f) => f as *mut c_void,
            None => ptr::null_mut(),
        }
    }
}

pub fn ui_heading(ui: *mut c_void, text: &str) {
    if let Some(f) = api().and_then(|a| a.gui_ui_heading_fn) {
        let c = to_cstr(text);
        unsafe {
            let _ = f(ui, c.as_ptr());
        }
    }
}

pub fn ui_label(ui: *mut c_void, text: &str) {
    if let Some(f) = api().and_then(|a| a.gui_ui_label_fn) {
        let c = to_cstr(text);
        unsafe {
            let _ = f(ui, c.as_ptr());
        }
    }
}

pub fn ui_small(ui: *mut c_void, text: &str) {
    if let Some(f) = api().and_then(|a| a.gui_ui_small_fn) {
        let c = to_cstr(text);
        unsafe {
            let _ = f(ui, c.as_ptr());
        }
    }
}

pub fn ui_colored_label(ui: *mut c_void, r: u8, g: u8, b: u8, a: u8, text: &str) {
    if let Some(f) = api().and_then(|api| api.gui_ui_colored_label_fn) {
        let c = to_cstr(text);
        unsafe {
            let _ = f(ui, r, g, b, a, c.as_ptr());
        }
    } else {
        ui_label(ui, text);
    }
}

pub fn ui_separator(ui: *mut c_void) {
    if let Some(f) = api().and_then(|a| a.gui_ui_separator_fn) {
        unsafe {
            let _ = f(ui);
        }
    }
}

pub fn ui_button(ui: *mut c_void, text: &str) -> bool {
    if let Some(f) = api().and_then(|a| a.gui_ui_button_fn) {
        let c = to_cstr(text);
        return unsafe { f(ui, c.as_ptr()) };
    }
    false
}

pub fn ui_checkbox(ui: *mut c_void, text: &str, value: &mut bool) -> bool {
    if let Some(f) = api().and_then(|a| a.gui_ui_checkbox_fn) {
        let c = to_cstr(text);
        return unsafe { f(ui, c.as_ptr(), value as *mut bool) };
    }
    false
}
