use super::*;
use xcap::image::RgbaImage;

// scRGB 的 1.0 表示 80 尼特。先还原此显示器的 SDR 白点，再编码为 sRGB。
// 以 FP16 位模式查表，长截图的每一帧共用同一张表。
fn srgb_table(white: f32) -> Vec<u8> {
    let mut table = vec![0; 65536];
    // 负数和次正规数在 8 位输出中均为 0。正正规数只需调整指数偏移和尾数位置。
    for (bits, v) in table[..0x7c00].iter_mut().enumerate().skip(0x400) {
        let linear = f32::from_bits(((bits as u32) << 13) + ((127 - 15) << 23)) / white;
        let srgb = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1. / 2.4) - 0.055
        };
        *v = (srgb * 255.).round() as u8;
    }
    table
}

pub(crate) struct HdrCapture {
    desktop: Desktop,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    table: Vec<u8>,
    _runtime: WinRt,
}

impl HdrCapture {
    pub fn open(origin: (i32, i32), screen: (u32, u32), crop: [u32; 4]) -> Option<Self> {
        let target = crate::platform::display::DisplayTarget::at(origin)?;
        if !target.hdr() {
            return None;
        }
        let white = target.white_level()? as f32 / 1000.;
        Self::new(origin, screen, crop, white)
            .inspect_err(|_e| {
                debug_log!("HDR 采集不可用，使用常规截图：{_e}");
            })
            .ok()
    }

    fn new(origin: (i32, i32), screen: (u32, u32), crop: [u32; 4], white: f32) -> Result<Self> {
        let runtime = WinRt::new(RO_INIT_MULTITHREADED)?;
        let (device, context) = create_device()?;
        let desktop = Desktop::new(
            &device,
            origin,
            screen,
            crop,
            DirectXPixelFormat::R16G16B16A16Float,
            false,
        )?;
        let staging = texture(
            &device,
            crop[2] - crop[0],
            crop[3] - crop[1],
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            0,
        )?;
        let table = srgb_table(white);
        let start = Instant::now();
        while !desktop.copy_latest(&context, &staging)? {
            if start.elapsed() > Duration::from_millis(500) {
                return Err("等待 HDR 截图超时".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(Self {
            desktop,
            context,
            staging,
            table,
            _runtime: runtime,
        })
    }

    pub fn capture(&self) -> Result<RgbaImage> {
        // 桌面静止时可能没有新帧，此时暂存纹理仍是上一帧。
        self.desktop.copy_latest(&self.context, &self.staging)?;
        self.current_frame()
    }

    pub fn current_frame(&self) -> Result<RgbaImage> {
        let region = self.desktop.region;
        let (width, height) = (region.right - region.left, region.bottom - region.top);
        let mut image = RgbaImage::new(width, height);
        let mut data = D3D11_MAPPED_SUBRESOURCE::default();
        let lut = &self.table;
        unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut data))?;
            // 映射的 FP16 纹理按行对齐，不能假定相邻行之间没有填充。
            for (y, row) in image.rows_mut().enumerate() {
                let ptr = data.pData.byte_add(y * data.RowPitch as usize);
                let src = std::slice::from_raw_parts(ptr.cast::<[u16; 4]>(), width as usize);
                for (out, &[r, g, b, _]) in row.zip(src) {
                    out.0 = [lut[r as usize], lut[g as usize], lut[b as usize], 255];
                }
            }
            self.context.Unmap(&self.staging, 0);
        }
        Ok(image)
    }
}

#[cfg(test)]
#[path = "tests/hdr.rs"]
mod tests;
