use std::rc::Rc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MATRIX_3X2_F, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain2,
};
use windows::core::Interface;
use windows_reactor::*;

/// How often a lost graphics device is looked for, since a still image is not drawn again.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// An image of 8-bit BGRA pixels, rows top to bottom.
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Where an image is drawn inside an area, both in the area's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    image: (u32, u32),
}

/// Centers an image in an area at the largest size that shows all of it.
pub fn fit(image: (u32, u32), area: (f64, f64)) -> Option<Placement> {
    let (image_width, image_height) = (f64::from(image.0), f64::from(image.1));
    let scale = (area.0 / image_width).min(area.1 / image_height);
    if image.0 == 0 || image.1 == 0 || scale <= 0.0 {
        return None;
    }
    let (width, height) = (image_width * scale, image_height * scale);
    Some(Placement {
        x: (area.0 - width) / 2.0,
        y: (area.1 - height) / 2.0,
        width,
        height,
        image,
    })
}

impl Placement {
    /// The image pixel under a point of the area, or nothing outside the image.
    pub fn to_image(self, x: f64, y: f64) -> Option<(u32, u32)> {
        let (x, y) = ((x - self.x) / self.width, (y - self.y) / self.height);
        let inside = 0.0..=1.0;
        (inside.contains(&x) && inside.contains(&y)).then(|| {
            let pixel = |at: f64, size: u32| ((at * f64::from(size)) as u32).min(size - 1);
            (pixel(x, self.image.0), pixel(y, self.image.1))
        })
    }

    /// The point of the image closest to a point of the area. The right and bottom edges are one
    /// past the last pixel.
    pub fn nearest(self, x: f64, y: f64) -> (u32, u32) {
        let pixel = |at: f64, size: u32| (at.clamp(0.0, 1.0) * f64::from(size)) as u32;
        (
            pixel((x - self.x) / self.width, self.image.0),
            pixel((y - self.y) / self.height, self.image.1),
        )
    }

    /// Where a point of the image is in the area.
    pub fn to_area(self, x: u32, y: u32) -> (f64, f64) {
        (
            self.x + f64::from(x) / self.pixels(),
            self.y + f64::from(y) / self.pixels(),
        )
    }

    /// How many image pixels one unit of the area covers.
    pub fn pixels(self) -> f64 {
        f64::from(self.image.0) / self.width
    }
}

#[derive(Clone)]
struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

/// The device every surface draws with. Creating one takes long enough to notice.
static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

impl Device {
    /// The shared device, unless there is none yet or it's lost or being created.
    fn ready() -> Option<Self> {
        let device = DEVICE.try_lock().ok()?;
        device.as_ref().filter(|device| !device.lost()).cloned()
    }

    fn create() -> windows::core::Result<Self> {
        let mut shared = DEVICE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(device) = shared.as_ref().filter(|device| !device.lost()) {
            return Ok(device.clone());
        }
        let (mut device, mut context) = (None, None);
        let mut create = |driver| unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        create(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create(D3D_DRIVER_TYPE_WARP))?;
        let device = Self {
            device: device.expect("a created device"),
            context: context.expect("a created device's context"),
        };
        *shared = Some(device.clone());
        Ok(device)
    }

    fn lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }
}

struct Gpu {
    device: Device,
    chain: IDXGISwapChain2,
    size: (u32, u32),
}

impl Gpu {
    fn new(device: Device, size: (u32, u32)) -> windows::core::Result<Self> {
        let description = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let chain = unsafe {
            let factory: IDXGIFactory2 = device
                .device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .GetParent()?;
            factory
                .CreateSwapChainForComposition(&device.device, &description, None)?
                .cast()?
        };
        Ok(Self {
            device,
            chain,
            size,
        })
    }

    /// The swap chain keeps the image's own size, and the compositor scales it into place.
    fn draw(&mut self, image: &Bgra, placement: Placement) -> windows::core::Result<()> {
        let size = (image.width, image.height);
        let matrix = DXGI_MATRIX_3X2_F {
            _11: (placement.width / f64::from(size.0)) as f32,
            _22: (placement.height / f64::from(size.1)) as f32,
            _31: placement.x as f32,
            _32: placement.y as f32,
            ..Default::default()
        };
        unsafe {
            if self.size != size {
                self.chain.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.size = size;
            }
            let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            self.device.context.UpdateSubresource(
                &buffer,
                0,
                None,
                image.pixels.as_ptr().cast(),
                image.width * 4,
                0,
            );
            // This only takes effect with the next frame presented.
            self.chain.SetMatrixTransform(&matrix)?;
            // Waiting for the display here would hold up the interface thread.
            self.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    fn attach(&self, panel: &ElementRef<SwapChainPanel>) {
        // windows-reactor uses another version of windows-core, so the reference changes hands as
        // a plain pointer.
        let chain = unsafe { windows_core::Interface::from_raw(self.chain.clone().into_raw()) };
        _ = panel.request_set_swap_chain(chain, |_| {});
    }
}

#[derive(Clone)]
pub struct SurfaceInput {
    pub image: Option<Rc<Bgra>>,
    /// Stretch the image over the whole area, for one that has almost its shape.
    pub fill: bool,
    /// What assistive technology calls the picture.
    pub name: String,
}

impl PartialEq for SurfaceInput {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.fill == other.fill
            && match (&self.image, &other.image) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

pub enum Message {
    Panel(SwapChainPanelEvent),
    /// Whether creating the shared device succeeded.
    Device(bool),
    Check,
}

/// Shows an image scaled to fit, fast enough for video.
pub struct Surface {
    panel: ElementRef<SwapChainPanel>,
    binding: Option<SwapChainPanelBinding>,
    area: (f64, f64),
    image: Option<Rc<Bgra>>,
    fill: bool,
    gpu: Option<Gpu>,
    /// The shared device was asked for. After a failure the next check asks again.
    asked: bool,
    check: ComponentTimer,
}

impl Surface {
    fn draw(&mut self, context: &ComponentContext<Self>) {
        let Some(image) = self.image.clone() else {
            if self.gpu.take().is_some() {
                _ = self.panel.request_clear_swap_chain(|_| {});
            }
            return;
        };
        let size = (image.width, image.height);
        let Some(mut placement) = fit(size, self.area).filter(|_| self.binding.is_some()) else {
            return;
        };
        if self.fill {
            (placement.x, placement.y) = (0.0, 0.0);
            (placement.width, placement.height) = self.area;
        }
        // A device that fails is dropped, and the next image or check tries a new one.
        if self.gpu.is_none() {
            let Some(device) = Device::ready() else {
                if !self.asked {
                    self.asked = true;
                    context.spawn_background(|_| Message::Device(Device::create().is_ok()));
                }
                return;
            };
            self.gpu = Gpu::new(device, size).ok();
            if let Some(gpu) = &self.gpu {
                gpu.attach(&self.panel);
            }
        }
        if let Some(gpu) = &mut self.gpu
            && gpu.draw(&image, placement).is_err()
        {
            self.gpu = None;
        }
    }
}

impl Component for Surface {
    type Input = SurfaceInput;
    type Message = Message;

    fn create(input: &SurfaceInput, context: &ComponentContext<Self>) -> Self {
        Self {
            panel: ElementRef::new(),
            binding: None,
            area: (0.0, 0.0),
            image: input.image.clone(),
            fill: input.fill,
            gpu: None,
            asked: false,
            check: context.set_local_timeout(CHECK_INTERVAL, || Message::Check),
        }
    }

    fn input_changed(&mut self, input: &SurfaceInput, context: &ComponentContext<Self>) {
        self.image = input.image.clone();
        self.fill = input.fill;
        self.draw(context);
    }

    fn update(&mut self, message: Message, context: &ComponentContext<Self>) {
        match message {
            Message::Panel(SwapChainPanelEvent::Metrics {
                binding,
                width,
                height,
                ..
            }) => {
                self.area = (width, height);
                if self.binding.replace(binding) != Some(binding) {
                    self.gpu = None;
                }
                self.draw(context);
            }
            Message::Panel(SwapChainPanelEvent::Rendering) => {}
            Message::Device(created) => {
                if created {
                    self.asked = false;
                    self.draw(context);
                }
            }
            Message::Check => {
                self.asked = false;
                if self.gpu.as_ref().is_none_or(|gpu| gpu.device.lost()) {
                    self.gpu = None;
                    self.draw(context);
                }
                self.check = context.set_local_timeout(CHECK_INTERVAL, || Message::Check);
            }
        }
    }

    fn view(&self, input: &SurfaceInput, context: &mut ViewContext<Self>) -> View {
        let sender = context.sender();
        let panel = self.panel.clone();
        context.use_effect_guard("metrics", (), move || {
            panel.observe_surface_metrics(move |event| _ = sender.send(Message::Panel(event)))
        });
        SwapChainPanel::new()
            .element_ref(&self.panel)
            .automation_name(&input.name)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_is_scaled_and_centered() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(
            (placed.x, placed.y, placed.width, placed.height),
            (0.0, 175.0, 800.0, 450.0)
        );
    }

    #[test]
    fn empty_bands_are_outside_the_image() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(placed.to_image(400.0, 174.0), None);
        assert_eq!(placed.to_image(400.0, 626.0), None);
        assert_eq!(placed.to_image(-1.0, 400.0), None);
        assert_eq!(placed.to_image(400.0, 400.0), Some((960, 540)));
    }

    #[test]
    fn corners_map_to_the_first_and_last_pixel() {
        let placed = fit((1920, 1080), (800.0, 800.0)).unwrap();
        assert_eq!(placed.to_image(0.0, 175.0), Some((0, 0)));
        assert_eq!(placed.to_image(800.0, 625.0), Some((1919, 1079)));
    }

    #[test]
    fn empty_area_or_image_has_no_placement() {
        assert_eq!(fit((1920, 1080), (0.0, 800.0)), None);
        assert_eq!(fit((1920, 1080), (800.0, 0.0)), None);
        assert_eq!(fit((0, 1080), (800.0, 800.0)), None);
    }
}
