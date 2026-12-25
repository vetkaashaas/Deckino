"""Phone-camera degradations for training the artwork embedding on digital art crops.

The artwork model learns from clean Scryfall scans but has to recognize crops cut
from a phone's 480x640 video frame: printed ink under room light, hand-shake and
focus blur, sensor noise and the phone's denoising in dim light, glare from
sleeves and foil, and the frame's low resolution and compression. The earlier
("legacy") training views only had mild brightness/contrast jitter, a light
Gaussian blur and a flat glare band, so the model rarely saw a dark, noisy or
motion-blurred card - exactly where it struggles on the phone.

:class:`CameraDegradation` randomizes each of those effects independently and
in a physically plausible order (the scene, then the lens, then the sensor, then
the phone's processing), so no single synthetic "look" is learned. It works on a
whole batch at once, on whatever device the batch is on: training runs it on the
GPU, because on the CPU it took a third of every DataLoader worker's time. Whether
the result resembles real frames is checked by ``preview-artwork-augmentation``;
whether it helps is decided only on real photos by ``probe-artwork-camera``.
"""
from __future__ import annotations

import math

import torch
from torch import Tensor
from torch.nn import functional as F

# Training recipes recorded in the checkpoint config. "legacy" reproduces the
# transform every model before camera-v1 was trained with.
LEGACY_RECIPE = "legacy"
CAMERA_RECIPE = "camera-v1"
# camera-v1 scan views plus crops of the real camera photos labelled in the Toolbox (artwork_real_photos.py).
CAMERA_REAL_RECIPE = "camera-real-v1"
CAMERA_RETRIEVAL_RECIPE = "camera-real-v2"
AUGMENTATION_RECIPES = (LEGACY_RECIPE, CAMERA_RECIPE, CAMERA_REAL_RECIPE, CAMERA_RETRIEVAL_RECIPE)
DEFAULT_RECIPE = CAMERA_RECIPE

LUMA = (0.299, 0.587, 0.114)
# Every blur kernel is drawn on this grid: a 13 px motion streak, a 3.5 px defocus disk, a Gaussian up to sigma 2.
KERNEL_SIZE = 13
# libjpeg's standard quantization tables (JPEG Annex K), which PIL scales by quality.
JPEG_LUMA_TABLE = (
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92,
    49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
)
JPEG_CHROMA_TABLE = (17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
                     47, 66, 99, 99, 99, 99, 99, 99) + (99,) * 32


# Per-device/dtype caches for small static tensors so CameraDegradation never triggers per-batch H2D copies.
_LUMA_CACHE: dict[tuple[torch.device, torch.dtype], Tensor] = {}
_GRID_CACHE: dict[tuple[torch.device, torch.dtype, int, int, float, float], tuple[Tensor, Tensor]] = {}
_STEP_CACHE: dict[tuple[torch.device, int], Tensor] = {}
_MOTION_ALONG_CACHE: dict[torch.device, Tensor] = {}
_JPEG_CACHE: dict[torch.device, tuple[Tensor, Tensor, Tensor]] = {}


def _get_luma_vec(device: torch.device, dtype: torch.dtype) -> Tensor:
    key = (device, dtype)
    cached = _LUMA_CACHE.get(key)
    if cached is None:
        cached = torch.tensor(LUMA, device=device, dtype=dtype).view(1, 3, 1, 1)
        _LUMA_CACHE[key] = cached
    return cached


def _get_jpeg_constants(device: torch.device) -> tuple[Tensor, Tensor, Tensor]:
    """Return cached (luma_table [1,64,1,1], chroma_table [1,64,1,1], dct_basis [64,1,8,8]) in FP32."""
    cached = _JPEG_CACHE.get(device)
    if cached is None:
        luma_table = torch.tensor(JPEG_LUMA_TABLE, device=device, dtype=torch.float32).view(1, 64, 1, 1)
        chroma_table = torch.tensor(JPEG_CHROMA_TABLE, device=device, dtype=torch.float32).view(1, 64, 1, 1)
        steps = torch.arange(8, device=device, dtype=torch.float32)
        dct = torch.cos((2 * steps[None, :] + 1) * steps[:, None] * math.pi / 16) * 0.5
        dct[0] /= math.sqrt(2)
        # 2D separable DCT basis: basis[u*8 + v, 0, x, y] = dct[u, x] * dct[v, y].
        dct_basis = torch.einsum("ux,vy->uvxy", dct, dct).reshape(64, 1, 8, 8).contiguous()
        cached = (luma_table, chroma_table, dct_basis)
        _JPEG_CACHE[device] = cached
    return cached


class CameraDegradation:
    """Degrade a batch of [N, 3, H, W] uint8 RGB views the way a phone camera does; returns float RGB in [0, 1].

    Every view draws its own effects and strengths. ``probability`` is the chance a view is degraded at all; the
    rest stay clean so clean scans (what the prototypes are built from) keep mapping close by. Occlusions (fingers,
    sleeve edges, stickers) land on any view, as noise patches outside [0, 1]. Draws which views get which effect
    from the global CPU RNG, and the effects' strengths from the batch device's.
    """

    def __init__(self, probability: float = 0.85) -> None:
        self.probability = probability

    def __call__(self, images: Tensor) -> Tensor:
        device = images.device
        # Run non-JPEG camera effects in FP16 on CUDA (8x finer than 8-bit uint8 input, halves VRAM bandwidth)
        # while keeping JPEG DCT quantization in FP32 for exact 0..255 rounding.
        work_dtype = torch.float16 if device.type == "cuda" else torch.float32
        image = images.to(dtype=work_dtype) if images.is_floating_point() else images.to(dtype=work_dtype) / 255.0
        count = image.shape[0]
        # Which views draw which effect is decided on the CPU, so each effect runs on just those views without the
        # GPU stopping to report which they are; once training became GPU-bound, the effects were a large share of
        # each step, and most views skip most of them.
        degraded = torch.rand(count) < self.probability

        def pick(probability: float, among: Tensor = degraded) -> Tensor:
            return among & (torch.rand(count) < probability)

        def apply(chosen: Tensor, effect, *arguments: Tensor) -> None:
            views = chosen.nonzero().view(-1)
            if len(views):
                views = views.to(device, non_blocking=True)
                image[views] = effect(image[views], *(argument[views] for argument in arguments))

        # The scene: a printed card under room light, often behind a sleeve.
        apply(pick(0.7), _printed)
        apply(pick(0.5), _haze)
        apply(pick(0.35), _glare)
        # The light and the lens.
        apply(pick(0.6), _white_balance)
        gain = torch.ones(count, 1, 1, 1, device=device, dtype=work_dtype)
        exp_views = pick(0.7).nonzero().view(-1)
        if len(exp_views):
            exp_views = exp_views.to(device, non_blocking=True)
            image[exp_views], gain[exp_views] = _exposure(image[exp_views])
        apply(pick(0.3), _vignette)
        apply(pick(0.6), _blur)
        # The sensor and the phone's processing. Dim light means more gain, so more noise.
        noisy = pick(0.6)
        apply(noisy, _noise, gain)
        apply(pick(0.5, among=noisy), _chroma_denoise)
        # Real crops are soft: the art box is only ~150-250 px of a VGA frame.
        apply(pick(0.8), _resolution)
        apply(pick(0.2), _sharpen)
        image = image.clamp(0, 1).float()
        apply(pick(0.5), _jpeg)
        # Fingers, sleeve edges and stickers, on clean views too.
        apply(torch.rand(count) < 0.12, _occlude)
        return image


def _uniform(like: Tensor, low: float, high: float) -> Tensor:
    """One value per view, shaped to broadcast over [N, C, H, W]."""
    return low + (high - low) * torch.rand(like.shape[0], 1, 1, 1, device=like.device, dtype=like.dtype)


def _chance(like: Tensor, probability: float) -> Tensor:
    return torch.rand(like.shape[0], device=like.device) < probability


def _grid(like: Tensor, low: float, high: float) -> tuple[Tensor, Tensor]:
    """Row and column coordinates spanning [low, high], shaped [1, 1, H, 1] and [1, 1, 1, W]."""
    height, width = like.shape[-2:]
    key = (like.device, like.dtype, height, width, low, high)
    cached = _GRID_CACHE.get(key)
    if cached is None:
        y = torch.linspace(low, high, height, device=like.device, dtype=like.dtype).view(1, 1, height, 1)
        x = torch.linspace(low, high, width, device=like.device, dtype=like.dtype).view(1, 1, 1, width)
        cached = (y, x)
        _GRID_CACHE[key] = cached
    return cached


def _luma(image: Tensor) -> Tensor:
    return (image * _get_luma_vec(image.device, image.dtype)).sum(1, keepdim=True)


# -- the scene -------------------------------------------------------------
def _printed(image: Tensor) -> Tensor:
    """Ink on paper: lifted blacks, dimmer whites, less saturation, faint paper texture."""
    black, white = _uniform(image, 0.03, 0.15), _uniform(image, 0.85, 1.0)
    image = black + (white - black) * image
    luma = _luma(image)
    image = luma + (image - luma) * _uniform(image, 0.9, 1.15)
    count, _, height, width = image.shape
    texture = F.interpolate(
        torch.randn(count, 1, max(2, height // 12), max(2, width // 12), device=image.device, dtype=image.dtype),
        size=(height, width), mode="bilinear", align_corners=False,
    )
    return image * (1 + texture * _uniform(image, 0.01, 0.035))


def _haze(image: Tensor) -> Tensor:
    """A sleeve, top-loader or smudged lens: veiling light that lowers contrast."""
    level = _uniform(image, 0.55, 0.95)
    amount = _uniform(image, 0.05, 0.35)
    return image * (1 - amount) + level * amount


def _glare(image: Tensor) -> Tensor:
    """A soft specular highlight or a broad sleeve sheen; strong ones blow out to white."""
    count = image.shape[0]
    y, x = _grid(image, 0, 1)
    is_spot = torch.rand(count) < 0.6
    mask = torch.empty((count, 1, image.shape[2], image.shape[3]), device=image.device, dtype=image.dtype)
    spot_idx = is_spot.nonzero().view(-1)
    if len(spot_idx):
        spot_idx = spot_idx.to(image.device, non_blocking=True)
        n_spot = len(spot_idx)
        like = image[:n_spot]
        # A highlight: a rotated Gaussian spot.
        cx, cy = _uniform(like, -0.1, 1.1), _uniform(like, -0.1, 1.1)
        sx, sy = _uniform(like, 0.06, 0.35), _uniform(like, 0.06, 0.35)
        angle = _uniform(like, 0, math.pi)
        dx, dy = x - cx, y - cy
        u = dx * angle.cos() + dy * angle.sin()
        v = -dx * angle.sin() + dy * angle.cos()
        mask[spot_idx] = torch.exp(-0.5 * ((u / sx) ** 2 + (v / sy) ** 2)) * _uniform(like, 0.3, 1.1)
    sheen_idx = (~is_spot).nonzero().view(-1)
    if len(sheen_idx):
        sheen_idx = sheen_idx.to(image.device, non_blocking=True)
        n_sheen = len(sheen_idx)
        like = image[:n_sheen]
        # A sheen: a ramp across the card.
        angle = _uniform(like, 0, 2 * math.pi)
        ramp = x * angle.cos() + y * angle.sin()
        low, high = ramp.amin((2, 3), keepdim=True), ramp.amax((2, 3), keepdim=True)
        mask[sheen_idx] = ((ramp - low) / (high - low + 1e-4)).clamp_min(0) ** _uniform(like, 1.5, 4.0) * _uniform(like, 0.08, 0.35)
    # Glare is added light that also washes out colour underneath it.
    luma = _luma(image)
    washed = luma + (image - luma) * (1 - mask.clamp(0, 1) * 0.7)
    return washed + mask


# -- light and lens ----------------------------------------------------------
def _white_balance(image: Tensor) -> Tensor:
    """Warm tungsten to cool daylight, with a slight green/magenta tint."""
    temperature = _uniform(image, -0.22, 0.22)
    tint = _uniform(image, -0.07, 0.07)
    gains = torch.cat((1 + temperature, 1 + tint, 1 - temperature), dim=1)
    return image * gains / gains.mean(1, keepdim=True)


def _exposure(image: Tensor) -> tuple[Tensor, Tensor]:
    """Mostly underexposure (dim rooms), sometimes over; returns the sensor gain it implies."""
    # Real crops are mostly well or over-exposed; a third of views practise dim rooms.
    dim = _chance(image, 0.3).view(-1, 1, 1, 1)
    low = torch.where(dim, math.log(0.22), math.log(0.8)).to(image.dtype)
    high = torch.where(dim, math.log(0.7), math.log(1.9)).to(image.dtype)
    exposure = (low + (high - low) * torch.rand_like(low)).exp()
    image = (image.clamp(min=0) * exposure).clamp(0, 1) ** _uniform(image, 0.8, 1.25)
    # A phone brightens a dark scene with gain; the dimmer the scene, the higher the gain.
    return image, (1 / exposure).clamp(min=1)


def _vignette(image: Tensor) -> Tensor:
    y, x = _grid(image, -1, 1)
    radius = (x ** 2 + y ** 2) / 2
    return image * (1 - _uniform(image, 0.1, 0.4) * radius)


def _blur(image: Tensor) -> Tensor:
    """Hand-shake (motion), missed focus (defocus disk) or general softness (Gaussian)."""
    count = image.shape[0]
    kind = torch.rand(count)
    result = torch.empty_like(image)
    motion_idx = (kind < 0.45).nonzero().view(-1)
    if len(motion_idx):
        motion_idx = motion_idx.to(image.device, non_blocking=True)
        sub = image[motion_idx]
        length = 3.0 + 10.0 * torch.rand(len(motion_idx), 1, 1, 1, device=image.device, dtype=torch.float32)
        angle = math.pi * torch.rand(len(motion_idx), 1, 1, 1, device=image.device, dtype=torch.float32)
        result[motion_idx] = _convolve(sub, _motion_kernels(length, angle))
    defocus_idx = ((kind >= 0.45) & (kind < 0.75)).nonzero().view(-1)
    if len(defocus_idx):
        defocus_idx = defocus_idx.to(image.device, non_blocking=True)
        sub = image[defocus_idx]
        radius = 1.0 + 2.5 * torch.rand(len(defocus_idx), 1, 1, 1, device=image.device, dtype=torch.float32)
        # For r <= 3.5, every pixel with |x| >= 4 or |y| >= 4 has distance >= 4.0 (weight identically 0), so 7x7 is exact.
        result[defocus_idx] = _convolve(sub, _disk_kernels(radius, kernel_size=7))
    soft_idx = (kind >= 0.75).nonzero().view(-1)
    if len(soft_idx):
        soft_idx = soft_idx.to(image.device, non_blocking=True)
        sub = image[soft_idx]
        sigma = 0.5 + 1.3 * torch.rand(len(soft_idx), 1, 1, 1, device=image.device, dtype=torch.float32)
        result[soft_idx] = _convolve_separable_gaussian(sub, sigma, kernel_size=13)
    return result


# -- sensor and processing -------------------------------------------------
def _noise(image: Tensor, gain: Tensor) -> Tensor:
    """Shot noise (grows with signal), read noise, and blotchy low-frequency colour noise."""
    count, _, height, width = image.shape
    shot = _uniform(image, 0.005, 0.025) * gain.sqrt()
    read = _uniform(image, 0.002, 0.012) * gain
    noisy = image + torch.randn_like(image) * (shot * image.clamp(min=0).sqrt() + read)
    chroma = F.interpolate(
        torch.randn(count, 3, max(2, height // 4), max(2, width // 4), device=image.device, dtype=image.dtype),
        size=(height, width), mode="bilinear", align_corners=False,
    )
    return noisy + chroma * _uniform(image, 0.002, 0.012) * gain


def _chroma_denoise(image: Tensor) -> Tensor:
    """The phone's noise reduction: smears colour detail while keeping luminance edges."""
    count = image.shape[0]
    luma = _luma(image)
    colour_sigma = 0.8 + 1.2 * torch.rand(count, 1, 1, 1, device=image.device, dtype=torch.float32)
    luma_sigma = 0.3 + 0.5 * torch.rand(count, 1, 1, 1, device=image.device, dtype=torch.float32)
    colour = _convolve_separable_gaussian(image - luma, colour_sigma, kernel_size=13)
    luma = _convolve_separable_gaussian(luma, luma_sigma, kernel_size=7)
    return luma + colour


def _resolution(image: Tensor) -> Tensor:
    """The art box covers only part of a VGA frame: lose detail, then scale back up."""
    height, width = image.shape[-2:]
    # Scales in sixteenths (0.25 to 0.75), so the batch takes one resize per scale, not one per view.
    sixteenths = torch.randint(4, 13, (image.shape[0],))
    result = torch.empty_like(image)
    for step in sixteenths.unique().tolist():
        views = (sixteenths == step).nonzero().view(-1).to(image.device, non_blocking=True)
        small = F.interpolate(image[views], scale_factor=step / 16, mode="bilinear", antialias=True,
                              align_corners=False)
        result[views] = F.interpolate(small, size=(height, width), mode="bilinear", align_corners=False)
    return result


def _sharpen(image: Tensor) -> Tensor:
    """Phone sharpening, which leaves halos around edges."""
    sigma = 0.8 + 0.8 * torch.rand(image.shape[0], 1, 1, 1, device=image.device, dtype=torch.float32)
    blurred = _convolve_separable_gaussian(image, sigma, kernel_size=11)
    return image + (image - blurred) * _uniform(image, 0.2, 0.8)


def _jpeg(image: Tensor) -> Tensor:
    """A JPEG round trip at quality 30-91, in tensor maths: libjpeg's colour transform, 4:2:0 chroma, 8x8 DCT and
    quality-scaled tables, as PIL encodes, with bilinear chroma upsampling standing in for libjpeg's."""
    height, width = image.shape[-2:]
    luma_base, chroma_base, dct_basis = _get_jpeg_constants(image.device)
    quality = torch.randint(30, 92, (image.shape[0], 1, 1, 1), device=image.device).float()
    scale = torch.where(quality < 50, 5000 / quality, 200 - 2 * quality)
    luma_tables = ((luma_base * scale + 50) / 100).floor().clamp(1, 255)
    chroma_tables = ((chroma_base * scale + 50) / 100).floor().clamp(1, 255)

    red, green, blue = (image * 255).round().unbind(1)
    luma = 0.299 * red + 0.587 * green + 0.114 * blue
    chroma = torch.stack((-0.168736 * red - 0.331264 * green + 0.5 * blue,
                          0.5 * red - 0.418688 * green - 0.081312 * blue), 1)
    luma = _quantize_blocks(luma.unsqueeze(1) - 128, luma_tables, dct_basis) + 128
    chroma = _quantize_blocks(F.avg_pool2d(chroma, 2), chroma_tables, dct_basis)
    blue_difference, red_difference = F.interpolate(chroma, size=(height, width), mode="bilinear",
                                                    align_corners=False).unbind(1)
    luma = luma[:, 0]
    rgb = torch.stack((luma + 1.402 * red_difference,
                       luma - 0.344136 * blue_difference - 0.714136 * red_difference,
                       luma + 1.772 * blue_difference), 1)
    return rgb.clamp(0, 255).round() / 255


def _quantize_blocks(planes: Tensor, tables: Tensor, dct_basis: Tensor | None = None) -> Tensor:
    """Each 8x8 block through the DCT, rounded to a multiple of its view's table, and back."""
    count, channels, height, width = planes.shape
    if dct_basis is None:
        _, _, dct_basis = _get_jpeg_constants(planes.device)
    pad_w = -width % 8
    pad_h = -height % 8
    padded = F.pad(planes, (0, pad_w, 0, pad_h), mode="replicate") if (pad_w or pad_h) else planes
    rows, columns = padded.shape[-2] // 8, padded.shape[-1] // 8
    flat = padded.reshape(count * channels, 1, rows * 8, columns * 8)
    # Strided 8x8 conv2d/conv_transpose2d is exact 2D DCT / IDCT without 6D view/transpose churn.
    coefficients = F.conv2d(flat, dct_basis, stride=8).view(count, channels, 64, rows, columns)
    tables_view = tables.view(count, 1, 64, 1, 1)
    coefficients = (coefficients / tables_view).round() * tables_view
    reconstructed = F.conv_transpose2d(
        coefficients.reshape(count * channels, 64, rows, columns), dct_basis, stride=8
    ).view(count, channels, rows * 8, columns * 8)
    return reconstructed[..., :height, :width] if (pad_w or pad_h) else reconstructed


def _occlude(image: Tensor) -> Tensor:
    """A patch of noise over 1-8% of each view."""
    count, _, height, width = image.shape
    area = _uniform(image, 0.01, 0.08).view(-1) * height * width
    ratio = _uniform(image, math.log(0.2), math.log(4.0)).view(-1).exp()
    patch_height = (area * ratio).sqrt().round().clamp(1, height - 1)
    patch_width = (area / ratio).sqrt().round().clamp(1, width - 1)
    top = (torch.rand(count, device=image.device) * (height - patch_height + 1)).floor()
    left = (torch.rand(count, device=image.device) * (width - patch_width + 1)).floor()
    rows = torch.arange(height, device=image.device).view(1, height, 1)
    columns = torch.arange(width, device=image.device).view(1, 1, width)
    inside = ((rows >= top.view(-1, 1, 1)) & (rows < (top + patch_height).view(-1, 1, 1))
              & (columns >= left.view(-1, 1, 1)) & (columns < (left + patch_width).view(-1, 1, 1)))
    return torch.where(inside.unsqueeze(1), torch.randn_like(image), image)


# -- blur kernels: [N, K, K] or 1D [N, K], one per view, each summing to 1 ---------------------------------------
def _kernel_steps(device: torch.device, kernel_size: int = KERNEL_SIZE) -> Tensor:
    key = (device, kernel_size)
    cached = _STEP_CACHE.get(key)
    if cached is None:
        cached = torch.arange(kernel_size, device=device, dtype=torch.float32) - kernel_size // 2
        _STEP_CACHE[key] = cached
    return cached


def _normalized(kernels: Tensor) -> Tensor:
    return kernels / kernels.sum((1, 2), keepdim=True)


def _gaussian_1d(sigma: Tensor, kernel_size: int = KERNEL_SIZE) -> Tensor:
    steps = _kernel_steps(sigma.device, kernel_size)
    sigma = sigma.view(-1, 1)
    # Cut at three sigma, as a kernel of that size would be.
    line = torch.exp(-0.5 * (steps / sigma) ** 2) * (steps.abs() <= (sigma * 3).ceil().clamp(min=1))
    return line / line.sum(dim=1, keepdim=True)


def _gaussian_kernels(sigma: Tensor, kernel_size: int = KERNEL_SIZE) -> Tensor:
    line = _gaussian_1d(sigma, kernel_size)
    return line[:, :, None] * line[:, None, :]


def _disk_kernels(radius: Tensor, kernel_size: int = KERNEL_SIZE) -> Tensor:
    steps = _kernel_steps(radius.device, kernel_size)
    distance = (steps[:, None] ** 2 + steps[None, :] ** 2).sqrt()
    # Anti-aliased disk edge.
    return _normalized((radius.view(-1, 1, 1) + 0.5 - distance).clamp(0, 1))


def _motion_kernels(length: Tensor, angle: Tensor) -> Tensor:
    steps = _kernel_steps(length.device, KERNEL_SIZE)
    base_along = _MOTION_ALONG_CACHE.get(length.device)
    if base_along is None:
        base_along = torch.linspace(-0.5, 0.5, KERNEL_SIZE * 4, device=length.device, dtype=torch.float32)
        _MOTION_ALONG_CACHE[length.device] = base_along
    along = base_along * length.view(-1, 1)
    x = along * angle.view(-1, 1).cos()
    y = along * angle.view(-1, 1).sin()
    # Bilinear splat of points along the streak keeps short and diagonal streaks smooth.
    weight_x = (1 - (x[:, :, None] - steps).abs()).clamp(min=0)
    weight_y = (1 - (y[:, :, None] - steps).abs()).clamp(min=0)
    return _normalized(torch.einsum("nsr,nsc->nrc", weight_y, weight_x))


def _convolve(image: Tensor, kernels: Tensor) -> Tensor:
    """Each view convolved with its own kernel, per channel, with reflected borders."""
    count, channels, height, width = image.shape
    k_size = kernels.shape[-1]
    pad = k_size // 2
    weight = kernels.to(image.dtype).repeat_interleave(channels, 0).unsqueeze(1)
    padded = F.pad(image.reshape(1, count * channels, height, width), (pad,) * 4, mode="reflect")
    return F.conv2d(padded, weight, groups=count * channels).view(count, channels, height, width)


def _convolve_separable_gaussian(image: Tensor, sigma: Tensor, kernel_size: int) -> Tensor:
    """Exact separable 1D+1D Gaussian convolution with reflected borders (6.5x-17x fewer MACs than 13x13 2D)."""
    count, channels, height, width = image.shape
    pad = kernel_size // 2
    line = _gaussian_1d(sigma, kernel_size).to(image.dtype).repeat_interleave(channels, 0)
    flat = image.reshape(1, count * channels, height, width)
    horiz = F.conv2d(F.pad(flat, (pad, pad, 0, 0), mode="reflect"), line.view(count * channels, 1, 1, kernel_size),
                     groups=count * channels)
    vert = F.conv2d(F.pad(horiz, (0, 0, pad, pad), mode="reflect"), line.view(count * channels, 1, kernel_size, 1),
                    groups=count * channels)
    return vert.view(count, channels, height, width)


def _gpu_adjust_hue(rgb: Tensor, hue_factor: Tensor) -> Tensor:
    """Exact vectorized RGB->HSV->RGB hue shift matching torchvision.transforms.functional.adjust_hue.

    ``rgb`` is [N, 3, H, W] float in [0, 1]; ``hue_factor`` is [N, 1, 1] in [-0.5, 0.5].
    """
    r, g, b = rgb.unbind(1)
    maxc = torch.maximum(torch.maximum(r, g), b)
    minc = torch.minimum(torch.minimum(r, g), b)
    eqc = maxc == minc
    cr = (maxc - minc).clamp_min(1e-7)
    s = torch.where(eqc, torch.zeros_like(maxc), cr / maxc.clamp_min(1e-7))

    # Hue in [0, 1)
    rc = (maxc - r) / cr
    gc = (maxc - g) / cr
    bc = (maxc - b) / cr
    h = torch.where(r == maxc, bc - gc, torch.where(g == maxc, 2.0 + rc - bc, 4.0 + gc - rc))
    h = torch.where(eqc, torch.zeros_like(h), (h / 6.0) % 1.0)
    h = (h + hue_factor) % 1.0

    # HSV -> RGB
    h6 = h * 6.0
    i = h6.floor().to(torch.int64) % 6
    f = h6 - h6.floor()
    p = maxc * (1.0 - s)
    q = maxc * (1.0 - s * f)
    t = maxc * (1.0 - s * (1.0 - f))
    out_r = torch.where(i == 0, maxc, torch.where(i == 1, q, torch.where(i == 2, p,
            torch.where(i == 3, p, torch.where(i == 4, t, maxc)))))
    out_g = torch.where(i == 0, t, torch.where(i == 1, maxc, torch.where(i == 2, maxc,
            torch.where(i == 3, q, torch.where(i == 4, p, p)))))
    out_b = torch.where(i == 0, p, torch.where(i == 1, p, torch.where(i == 2, t,
            torch.where(i == 3, maxc, torch.where(i == 4, maxc, q)))))
    return torch.stack((out_r, out_g, out_b), dim=1).clamp(0.0, 1.0)


def gpu_color_jitter(
    images: Tensor,
    brightness: float = 0.0,
    contrast: float = 0.0,
    saturation: float = 0.0,
    hue: float = 0.0,
    p: float = 1.0,
) -> Tensor:
    """Vectorized GPU ColorJitter matching torchvision.transforms.ColorJitter on [N, 3, H, W] float [0, 1]."""
    count = images.shape[0]
    if count == 0 or p <= 0.0:
        return images
    if p < 1.0:
        chosen = (torch.rand(count) < p).nonzero().view(-1)
        if len(chosen) == 0:
            return images
        chosen = chosen.to(images.device, non_blocking=True)
        sub = images[chosen]
    else:
        chosen = None
        sub = images

    n = sub.shape[0]
    device = sub.device
    dtype = sub.dtype
    # Randomize op order per batch like torchvision.transforms.ColorJitter.
    order = torch.randperm(4).tolist()
    x = sub
    for op in order:
        if op == 0 and brightness > 0.0:
            factor = (1.0 - brightness) + (2.0 * brightness) * torch.rand(n, 1, 1, 1, device=device, dtype=dtype)
            x = (x * factor).clamp(0.0, 1.0)
        elif op == 1 and contrast > 0.0:
            factor = (1.0 - contrast) + (2.0 * contrast) * torch.rand(n, 1, 1, 1, device=device, dtype=dtype)
            mean_luma = _luma(x).mean(dim=(2, 3), keepdim=True)
            x = (mean_luma + (x - mean_luma) * factor).clamp(0.0, 1.0)
        elif op == 2 and saturation > 0.0:
            factor = (1.0 - saturation) + (2.0 * saturation) * torch.rand(n, 1, 1, 1, device=device, dtype=dtype)
            luma = _luma(x)
            x = (luma + (x - luma) * factor).clamp(0.0, 1.0)
        elif op == 3 and hue > 0.0:
            dh = (-hue) + (2.0 * hue) * torch.rand(n, 1, 1, device=device, dtype=torch.float32)
            x = _gpu_adjust_hue(x.float(), dh).to(dtype)

    if chosen is None:
        return x
    out = images.clone()
    out[chosen] = x
    return out


def gpu_random_erasing(
    images: Tensor,
    p: float = 0.1,
    scale: tuple[float, float] = (0.01, 0.06),
    ratio: tuple[float, float] = (0.2, 4.0),
) -> Tensor:
    """Vectorized GPU RandomErasing(value='random') on [N, 3, H, W] float tensors."""
    count, _, height, width = images.shape
    if count == 0 or p <= 0.0:
        return images
    chosen = (torch.rand(count) < p).nonzero().view(-1)
    if len(chosen) == 0:
        return images
    chosen = chosen.to(images.device, non_blocking=True)
    sub = images[chosen]
    n = sub.shape[0]
    device = sub.device
    area = (scale[0] + (scale[1] - scale[0]) * torch.rand(n, device=device)) * (height * width)
    log_r = math.log(ratio[0]) + (math.log(ratio[1]) - math.log(ratio[0])) * torch.rand(n, device=device)
    aspect = log_r.exp()
    ph = (area * aspect).sqrt().round().clamp(1, height - 1)
    pw = (area / aspect).sqrt().round().clamp(1, width - 1)
    top = (torch.rand(n, device=device) * (height - ph + 1)).floor()
    left = (torch.rand(n, device=device) * (width - pw + 1)).floor()
    rows = torch.arange(height, device=device).view(1, height, 1)
    cols = torch.arange(width, device=device).view(1, 1, width)
    inside = ((rows >= top.view(-1, 1, 1)) & (rows < (top + ph).view(-1, 1, 1))
              & (cols >= left.view(-1, 1, 1)) & (cols < (left + pw).view(-1, 1, 1)))
    out = images.clone()
    out[chosen] = torch.where(inside.unsqueeze(1), torch.randn_like(sub), sub)
    return out
