struct Slot<T> { msg: T }
impl<T> Slot<T> { fn wait_write(&self) {} } //@wwrite
struct Block<T> { next: u8, slots: [Slot<T>; 31] }
impl<T> Block<T> { fn wait_next(&self) -> *mut Block<T> { loop {} } } //@wnext
pub unsafe fn read<T>(token: *mut u8, offset: usize) {
    let block = token as *mut Block<T>;
    let slot = (*block).slots.get_unchecked(offset);
    slot.wait_write(); //= wwrite
}
pub unsafe fn start<T>(p: &std::sync::atomic::AtomicPtr<Block<T>>) {
    let block = p.load(0);
    let next = (*block).wait_next(); //= wnext
}
