// From wayshare (https://github.com/wesleygrimes/wayshare) at commit 257791a4, Apache-2.0.
// See NOTICE. Ennyn-vnc: only `Rect` is kept from wayshare's encode module.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
