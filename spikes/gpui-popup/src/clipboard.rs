//! 一次 OpenClipboard 里清空并写完所有格式。失败就等 15ms 再试，最多约 300ms。
//! 不要先清空再另开一次去写，中间被抢走的话剪贴板会变成空的。

#[derive(Clone)]
pub enum Clip {
    Text(String),
    Files(Vec<String>),
    Image(Vec<u8>),
}

pub fn write(item: &Clip) -> Result<&'static str, String> {
    #[cfg(windows)]
    {
        windows_write(item)
    }
    #[cfg(not(windows))]
    {
        let _ = item;
        Err("只有 Windows 能写剪贴板".into())
    }
}

#[cfg(windows)]
fn windows_write(item: &Clip) -> Result<&'static str, String> {
    let formats = match item {
        Clip::Text(text) => {
            if text.is_empty() {
                return Err("没有可复制的文本".into());
            }
            vec![(13u32, utf16(text))]
        }
        Clip::Files(paths) => {
            if paths.is_empty() {
                return Err("没有文件路径".into());
            }
            let text = paths.join("\n");
            vec![(15u32, hdrop(paths)), (13u32, utf16(&text))]
        }
        Clip::Image(bytes) => vec![(image_format(bytes)?, image_bytes(bytes)?)],
    };
    let label = match item {
        Clip::Text(_) => "已复制",
        Clip::Files(paths) if paths.len() == 1 => "已复制文件",
        Clip::Files(_) => "已复制文件",
        Clip::Image(_) => "已复制图片",
    };
    put(&formats)?;
    Ok(label)
}

#[cfg(windows)]
fn image_format(bytes: &[u8]) -> Result<u32, String> {
    if bytes.starts_with(b"\x89PNG") {
        png_format()
    } else if bytes.starts_with(b"BM") || dib_header(bytes) {
        Ok(8)
    } else if bytes.is_empty() {
        Err("图片是空的".into())
    } else {
        Err("这版还不能复制这种图片".into())
    }
}

#[cfg(windows)]
fn image_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.starts_with(b"BM") {
        if bytes.len() <= 14 {
            return Err("图片数据不完整".into());
        }
        Ok(bytes[14..].to_vec())
    } else {
        Ok(bytes.to_vec())
    }
}

#[cfg(windows)]
fn dib_header(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && u32::from_le_bytes(bytes[0..4].try_into().unwrap_or([0; 4])) == 40
}

#[cfg(windows)]
fn png_format() -> Result<u32, String> {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    // 0.61 直接返回格式号，失败是 0。
    let fmt = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
    if fmt == 0 {
        Err("注册 PNG 格式失败".into())
    } else {
        Ok(fmt)
    }
}

#[cfg(windows)]
fn utf16(text: &str) -> Vec<u8> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for unit in units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(windows)]
fn hdrop(paths: &[String]) -> Vec<u8> {
    let mut wide = Vec::<u16>::new();
    for path in paths {
        wide.extend(path.encode_utf16());
        wide.push(0);
    }
    wide.push(0);
    let mut bytes = Vec::with_capacity(20 + wide.len() * 2);
    bytes.extend_from_slice(&20u32.to_le_bytes());
    bytes.extend_from_slice(&0i32.to_le_bytes());
    bytes.extend_from_slice(&0i32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    for unit in wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(windows)]
fn put(formats: &[(u32, Vec<u8>)]) -> Result<(), String> {
    use std::time::Duration;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    let mut last = String::from("写剪贴板失败");
    for _ in 0..20 {
        if let Err(err) = unsafe { OpenClipboard(None) } {
            last = format!("剪贴板被占用：{err}");
            std::thread::sleep(Duration::from_millis(15));
            continue;
        }
        let result = unsafe {
            (|| {
                EmptyClipboard().map_err(|err| format!("清空剪贴板失败：{err}"))?;
                for (format, bytes) in formats {
                    let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
                        .map_err(|err| format!("分配剪贴板内存失败：{err}"))?;
                    let locked = GlobalLock(handle);
                    if locked.is_null() {
                        global_free(handle);
                        return Err("锁定剪贴板内存失败".into());
                    }
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast(), bytes.len());
                    let _ = GlobalUnlock(handle);
                    if SetClipboardData(*format, Some(HANDLE(handle.0))).is_err() {
                        global_free(handle);
                        return Err("写入剪贴板格式失败".into());
                    }
                }
                Ok(())
            })()
        };
        let _ = unsafe { CloseClipboard() };
        match result {
            Ok(()) => return Ok(()),
            Err(err) => {
                last = err;
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    Err(last)
}

/// windows 0.61 去掉了 GlobalFree。写失败时这块内存还没交给系统，必须自己放掉。
#[cfg(windows)]
fn global_free(handle: windows::Win32::Foundation::HGLOBAL) {
    use windows::Win32::Foundation::HGLOBAL;
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalFree(hmem: HGLOBAL) -> HGLOBAL;
    }
    unsafe {
        let _ = GlobalFree(handle);
    }
}
