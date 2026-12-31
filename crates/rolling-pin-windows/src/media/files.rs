use super::{Bitmap, write_png};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsString,
    fs::{self, File},
    io::{BufWriter, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
    rc::Rc,
};
use windows::{
    Win32::{
        System::Com::IDataObject,
        UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName},
    },
    core::{Interface, PCWSTR},
};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        System::Ole::{DROPEFFECT_COPY, OleInitialize, OleUninitialize},
        UI::{
            Controls::Dialogs::{
                CommDlgExtendedError, GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR,
                OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            Shell::SHDoDragDrop,
        },
    },
    core::w,
};

pub(crate) fn save(owner: HWND, image: &Bitmap) -> Result<(), String> {
    let mut name = vec![0u16; 32_768];
    for (unit, ch) in name.iter_mut().zip("Pin.png".encode_utf16()) {
        *unit = ch;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!("PNG image (*.png)\0*.png\0"),
        nFilterIndex: 1,
        lpstrFile: name.as_mut_ptr(),
        nMaxFile: name.len() as u32,
        lpstrDefExt: w!("png"),
        lpstrTitle: w!("Save pin as PNG"),
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: the writable file buffer and static UTF-16 strings outlive
    // this synchronous call. No references into window state are held.
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        // SAFETY: query the error immediately on the dialog thread.
        let code = unsafe { CommDlgExtendedError() };
        return if code == 0 {
            Ok(())
        } else {
            Err(format!("Save dialog failed ({code:#x})"))
        };
    }
    let length = name
        .iter()
        .position(|&ch| ch == 0)
        .ok_or("Invalid save path")?;
    let path = PathBuf::from(OsString::from_wide(&name[..length]));
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err("Choose a filename ending in .png".into());
    }
    save_new(&path, image)
}

fn save_new(path: &Path, image: &Bitmap) -> Result<(), String> {
    let file =
        File::create_new(path).map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
    let mut output = BufWriter::new(file);
    let result =
        write_png(&mut output, image).and_then(|()| output.flush().map_err(|e| e.to_string()));
    drop(output);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

struct DragFile(PathBuf);

impl Drop for DragFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

thread_local! {
    // Shell clients may open the file after SHDoDragDrop returns. Each pin
    // reuses one private PNG until the corresponding window is destroyed.
    static FILES: RefCell<HashMap<HWND, Rc<DragFile>>> = RefCell::new(HashMap::new());
}

pub(crate) fn release_drag(owner: HWND) {
    FILES.with_borrow_mut(|files| files.remove(&owner));
}

struct Ole;

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: balances OleInitialize, including its S_FALSE result.
        unsafe { OleUninitialize() };
    }
}

pub(crate) fn drag(owner: HWND, image: &Bitmap) -> Result<(), String> {
    // SAFETY: reserved parameter must be null. The guard is dropped on this
    // same UI thread after the shell item and its data object are released.
    let result = unsafe { OleInitialize(ptr::null()) };
    if result < 0 {
        return Err(format!("Cannot initialize drag and drop ({result:#x})"));
    }
    let _ole = Ole;
    // Keep a local owner during the nested Shell message loop in case the
    // source pin closes. Never borrow the map while pumping messages.
    let file = FILES.with_borrow_mut(|files| -> Result<_, String> {
        if let Some(file) = files.get(&owner) {
            return Ok(Rc::clone(file));
        }
        let path =
            std::env::temp_dir().join(format!("rolling-pin-pin-{}.png", uuid::Uuid::new_v4()));
        save_new(&path, image)?;
        let file = Rc::new(DragFile(path));
        files.insert(owner, Rc::clone(&file));
        Ok(file)
    })?;
    let path: Vec<u16> = file.0.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: path is nul-terminated and valid for this call. The typed COM
    // wrappers own and release both interfaces on the initialized apartment.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }
        .map_err(|e| e.to_string())?;
    // SAFETY: BHID_DataObject requests the file's native IDataObject.
    let object: IDataObject =
        unsafe { item.BindToHandler(None, &BHID_DataObject) }.map_err(|e| e.to_string())?;
    let mut effect = 0;
    // SAFETY: object and effect outlive the drag. A null IDropSource lets
    // the Shell supply its default source, handling Escape and button-up.
    let result = unsafe {
        SHDoDragDrop(
            owner,
            object.as_raw(),
            ptr::null_mut(),
            DROPEFFECT_COPY,
            &mut effect,
        )
    };
    if result < 0 {
        return Err(format!("Cannot drag the pin ({result:#x})"));
    }
    Ok(())
}
