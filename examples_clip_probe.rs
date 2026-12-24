fn main() {
    // Wayland path probe: does arboard's wayland-data-control feature work here?
    match arboard::Clipboard::new() {
        Ok(mut c) => {
            let get = c.get_text();
            match c.set_text("mynet-clip-probe-wayland") {
                Ok(()) => println!("wayland set_text: OK"),
                Err(e) => println!("wayland set_text: ERR {e}"),
            }
            match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                Ok(t) => println!("readback: {t:?}"),
                Err(e) => println!("readback: ERR {e}"),
            }
            let _ = get;
        }
        Err(e) => println!("Clipboard::new: ERR {e}"),
    }
}
