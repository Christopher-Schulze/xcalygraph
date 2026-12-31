use shop::walk::Glob;
enum Entry { Y(Glob), X }
impl Entry { fn path(&self) -> &str { "" } } //@epath
struct Other; impl Other { fn path(&self) -> &str { "" } } //@opath
fn main() {
  let (tx, rx) = crossbeam_channel::bounded::<Entry>(100);
  let t = std::thread::spawn(move || { for dent in rx { dent.path(); } }); //= epath
  let (tx2, rx2) = std::sync::mpsc::channel::<Entry>();
  while let Ok(d) = rx2.recv() { d.path(); } //= epath
  let f = move |a: i32| {
    use shop::walk::WalkState::*;
    Continue
  };
}
