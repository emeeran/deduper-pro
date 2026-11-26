fn main() {
    let p = std::env::args().nth(1).unwrap();
    match deduper_core::similar::photo::decode(std::path::Path::new(&p)) {
        Ok(i) => println!("ok {}x{}", i.width(), i.height()),
        Err(e) => println!("err {e}"),
    }
}
