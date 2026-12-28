pub const RUNNING: u8 = 0;
pub const PAUSED: u8 = 1;
pub const STOPPED: u8 = 2;
pub const CANCELLED: u8 = 3;

#[derive(Clone, Copy)]
pub struct Spec {
    // 显示器左上角的物理坐标
    pub origin: (i32, i32),

    // 原始显示器物理像素尺寸
    pub screen: (u32, u32),

    // 相对于显示器的物理像素选区
    pub crop: [u32; 4],

    pub fps: u32,
    pub system_audio: bool,
    pub microphone: bool,
}

impl Spec {
    pub fn width(&self) -> u32 {
        self.crop[2] - self.crop[0]
    }

    pub fn height(&self) -> u32 {
        self.crop[3] - self.crop[1]
    }
}
