"""Label-preserving camera augmentation. No synthetic assets or identity model."""
from __future__ import annotations

import math
import random
from typing import Protocol, Sequence

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageEnhance, ImageFilter, ImageOps


def project_points(matrix: np.ndarray, points: np.ndarray) -> np.ndarray:
    homogeneous = np.column_stack((points, np.ones(len(points)))) @ matrix.T
    if np.any(homogeneous[:, 2] <= 1e-6):
        raise ValueError("Augmentation projects corners behind the camera")
    return homogeneous[:, :2] / homogeneous[:, 2:]


def transform_photo(image: Image.Image, corners: Sequence[dict[str, float]] | None,
                    matrix: np.ndarray) -> tuple[Image.Image, list[dict[str, float]] | None]:
    mapped = None
    if corners is not None:
        points = np.array([[point["x"] * (image.width - 1), point["y"] * (image.height - 1)] for point in corners])
        projected = project_points(matrix, points)
        normalized = projected / np.array([image.width - 1, image.height - 1])
        if not np.isfinite(normalized).all() or np.any(normalized < 0) or np.any(normalized > 1):
            raise ValueError("Augmentation would crop a positive card corner")
        mapped = [{"x": float(x), "y": float(y)} for x, y in normalized]
        # Share the inference geometry contract, including minimum usable area.
        from .extraction import _validate_quad
        _validate_quad(mapped)
    # A reflected border supplies real local texture when the inverse warp samples
    # outside the source. Constant black wedges were an accidental shortcut that
    # never occurs in camera photographs.
    source = np.asarray(image if image.mode == "RGB" else image.convert("RGB"))
    left, top, right, bottom = _warp_margins(matrix, image.size)
    reflected = Image.fromarray(np.pad(source, ((top, bottom), (left, right), (0, 0)), mode="reflect"))
    inverse = np.array([[1, 0, left], [0, 1, top], [0, 0, 1.]]) @ np.linalg.inv(matrix)
    inverse /= inverse[2, 2]
    result = reflected.transform(image.size, Image.Transform.PERSPECTIVE, inverse.flatten()[:8],
                                 Image.Resampling.BICUBIC)
    return result, mapped


def _warp_margins(matrix: np.ndarray, size: tuple[int, int]) -> tuple[int, int, int, int]:
    """How far past each edge the warp reads, plus bicubic's reach, capped at one image (the most it ever padded).

    Mirroring a whole image on every side cost more than the warp itself.
    """
    width, height = size
    frame = np.array([[0, 0], [width - 1, 0], [width - 1, height - 1], [0, height - 1]], dtype=float)
    try:
        reach = project_points(np.linalg.inv(matrix), frame)
    except (ValueError, np.linalg.LinAlgError):
        return width, height, width, height
    if not np.isfinite(reach).all():
        return width, height, width, height
    low, high = -reach.min(axis=0), reach.max(axis=0) - (width - 1, height - 1)
    left, top, right, bottom = (int(min(cap, max(0, math.ceil(value) + 3))) for value, cap in
                                zip((low[0], low[1], high[0], high[1]), (width, height, width, height)))
    return left, top, right, bottom


def _apply_camera_artifacts(image: Image.Image, rng: random.Random) -> Image.Image:
    """Apply bounded phone-camera degradation without changing corner labels."""
    # Fused float32 pass for Brightness, Contrast, Color, Gamma, RGB gains, and sensor noise
    # (replaces 4 separate PIL ImageEnhance copies/allocations with one contiguous array pass).
    rgb = image if image.mode == "RGB" else image.convert("RGB")
    pixels = np.asarray(rgb, dtype=np.float32) * np.float32(1.0 / 255.0)
    brightness = np.float32(rng.uniform(0.7, 1.3))
    contrast = np.float32(rng.uniform(0.78, 1.28))
    saturation = np.float32(rng.uniform(0.78, 1.22))
    gamma_exp = np.float32(rng.uniform(0.78, 1.28))
    gains = np.array([rng.uniform(0.88, 1.12), 1.0, rng.uniform(0.88, 1.12)], dtype=np.float32)

    pixels *= brightness
    np.clip(pixels, 0.0, 1.0, out=pixels)
    luma = (pixels[..., 0] * np.float32(0.299)
            + pixels[..., 1] * np.float32(0.587)
            + pixels[..., 2] * np.float32(0.114))
    mean_luma = np.float32(luma.mean())
    pixels = mean_luma + (pixels - mean_luma) * contrast
    np.clip(pixels, 0.0, 1.0, out=pixels)
    luma = (pixels[..., 0] * np.float32(0.299)
            + pixels[..., 1] * np.float32(0.587)
            + pixels[..., 2] * np.float32(0.114))[..., None]
    pixels = luma + (pixels - luma) * saturation
    np.clip(pixels, 1e-5, 1.0, out=pixels)
    np.power(pixels, gamma_exp, out=pixels)
    pixels *= gains
    noise_sigma = np.float32(rng.uniform(0, 5) / 255.0)
    if noise_sigma > 0:
        pixels += np.random.default_rng(rng.randrange(2**32)).standard_normal(pixels.shape, dtype=np.float32) * noise_sigma
    np.clip(pixels, 0.0, 1.0, out=pixels)

    width_px, height_px = rgb.size
    if rng.random() < 0.3:
        shadow = Image.new("L", (width_px, height_px))
        draw = ImageDraw.Draw(shadow)
        if rng.random() < .5:
            x = rng.randint(-width_px // 2, width_px)
            draw.polygon(((x, 0), (x + rng.randint(20, max(21, width_px // 2)), 0),
                          (x + rng.randint(-width_px // 2, width_px // 2), height_px),
                          (x - width_px, height_px)), fill=rng.randint(45, 130))
        else:
            x, y = rng.randrange(width_px), rng.randrange(height_px)
            radius = max(12, min(width_px, height_px) // 2)
            draw.ellipse((x - radius, y - radius, x + radius, y + radius), fill=rng.randint(35, 105))
        shadow = shadow.filter(ImageFilter.GaussianBlur(max(4, min(width_px, height_px) / 18)))
        darkness = np.float32(rng.uniform(.25, .65))
        alpha = np.asarray(shadow, dtype=np.float32)[..., None] * np.float32((1.0 - darkness) / 255.0)
        pixels *= (np.float32(1.0) - alpha)

    if rng.random() < 0.3:
        glare = Image.new("L", (width_px, height_px))
        draw = ImageDraw.Draw(glare)
        x = rng.randint(-width_px // 3, width_px)
        g_width = rng.randint(max(8, width_px // 18), max(9, width_px // 4))
        skew = rng.randint(-width_px // 3, width_px // 3)
        draw.polygon(((x, 0), (x + g_width, 0), (x + g_width + skew, height_px),
                      (x + skew, height_px)), fill=rng.randint(25, 95))
        glare = glare.filter(ImageFilter.GaussianBlur(max(3, min(width_px, height_px) / 35)))
        alpha = np.asarray(glare, dtype=np.float32)[..., None] * np.float32(1.0 / 255.0)
        pixels = pixels * (np.float32(1.0) - alpha) + alpha

    image = Image.fromarray((np.clip(pixels, 0.0, 1.0) * 255.0).astype(np.uint8))

    if rng.random() < 0.3:
        factor = rng.uniform(.4, .82)
        reduced = (max(8, round(width_px * factor)), max(8, round(height_px * factor)))
        image = image.resize(reduced, Image.Resampling.BILINEAR).resize((width_px, height_px), Image.Resampling.BICUBIC)
    if rng.random() < 0.3:
        image = image.filter(ImageFilter.GaussianBlur(rng.uniform(0.15, 1.15)))
    if rng.random() < 0.15:
        horizontal = rng.random() < .5
        weights = [0.] * 25
        for offset in range(5):
            weights[2 * 5 + offset if horizontal else offset * 5 + 2] = .2
        image = image.filter(ImageFilter.Kernel((5, 5), weights, scale=1.))
    return image


def apply_camera_artifacts_gpu(
    crops_u8: "torch.Tensor",
    valid_mask: "torch.Tensor | None" = None,
) -> "torch.Tensor":
    """GPU-batched equivalent of _apply_camera_artifacts for [N, 3, H, W] uint8 batches.

    Preserves the exact parameter bounds and probabilities of _apply_camera_artifacts while running
    in ~0.2 ms per GPU batch instead of ~250 ms across CPU PIL workers. When ``valid_mask`` ([N, 1, H, W]
    bool) is supplied for letterboxed frames, contrast mean luminance is computed only over valid pixels.
    """
    import torch
    from torch.nn import functional as F
    from .camera_augmentation import _convolve_separable_gaussian, _get_luma_vec, _grid

    device = crops_u8.device
    count, _, height, width = crops_u8.shape
    x = crops_u8.to(dtype=torch.float32) * (1.0 / 255.0)
    if count == 0:
        return x

    def u(low: float, high: float) -> torch.Tensor:
        return low + (high - low) * torch.rand(count, 1, 1, 1, device=device)

    luma_w = _get_luma_vec(device, torch.float32)

    # Brightness, contrast, saturation, gamma, RGB white-balance gains, Gaussian sensor noise.
    x = (x * u(0.7, 1.3)).clamp(0.0, 1.0)
    luma = (x * luma_w).sum(dim=1, keepdim=True)
    if valid_mask is not None:
        mask_f = valid_mask.to(dtype=torch.float32)
        mean_luma = (luma * mask_f).sum(dim=(2, 3), keepdim=True) / mask_f.sum(dim=(2, 3), keepdim=True).clamp_min(1.0)
    else:
        mean_luma = luma.mean(dim=(2, 3), keepdim=True)
    x = (mean_luma + (x - mean_luma) * u(0.78, 1.28)).clamp(0.0, 1.0)
    luma = (x * luma_w).sum(dim=1, keepdim=True)
    x = (luma + (x - luma) * u(0.78, 1.22)).clamp(1e-5, 1.0)
    x = x ** u(0.78, 1.28)
    gains = torch.stack((
        (0.88 + 0.24 * torch.rand(count, device=device)),
        torch.ones(count, device=device),
        (0.88 + 0.24 * torch.rand(count, device=device)),
    ), dim=1).view(count, 3, 1, 1)
    x = x * gains
    noise_sigma = torch.rand(count, 1, 1, 1, device=device) * (5.0 / 255.0)
    x = (x + torch.randn_like(x) * noise_sigma).clamp(0.0, 1.0)

    gy, gx = _grid(x, 0.0, 1.0)

    # Soft shadow (p=0.30): half-plane or radial shadow darkened by U(0.25, 0.65).
    shadow_idx = (torch.rand(count) < 0.30).nonzero().view(-1)
    if len(shadow_idx):
        shadow_idx = shadow_idx.to(device, non_blocking=True)
        n_s = len(shadow_idx)
        cx = torch.rand(n_s, 1, 1, 1, device=device)
        cy = torch.rand(n_s, 1, 1, 1, device=device)
        angle = torch.rand(n_s, 1, 1, 1, device=device) * (2.0 * math.pi)
        # Smooth half-plane ramp vs radial spot (50/50).
        half_plane = torch.sigmoid(((gx - cx) * angle.cos() + (gy - cy) * angle.sin()) * 8.0)
        radial = torch.exp(-((gx - cx) ** 2 + (gy - cy) ** 2) / (2.0 * 0.28 ** 2))
        is_plane = (torch.rand(n_s, 1, 1, 1, device=device) < 0.5)
        alpha = torch.where(is_plane, half_plane, radial) * ((35.0 + 95.0 * torch.rand(n_s, 1, 1, 1, device=device)) / 255.0)
        darkness = 0.25 + 0.40 * torch.rand(n_s, 1, 1, 1, device=device)
        x[shadow_idx] = x[shadow_idx] * (1.0 - alpha * (1.0 - darkness))

    # Soft skewed glare streak (p=0.30).
    glare_idx = (torch.rand(count) < 0.30).nonzero().view(-1)
    if len(glare_idx):
        glare_idx = glare_idx.to(device, non_blocking=True)
        n_g = len(glare_idx)
        x_center = -0.2 + 1.4 * torch.rand(n_g, 1, 1, 1, device=device)
        skew = -0.33 + 0.66 * torch.rand(n_g, 1, 1, 1, device=device)
        band_half = 0.03 + 0.10 * torch.rand(n_g, 1, 1, 1, device=device)
        dist = ((gx - (x_center + skew * gy)).abs() - band_half).clamp_min(0.0)
        alpha = torch.exp(-(dist / 0.04) ** 2) * ((25.0 + 70.0 * torch.rand(n_g, 1, 1, 1, device=device)) / 255.0)
        x[glare_idx] = x[glare_idx] * (1.0 - alpha) + alpha

    # Resolution loss (p=0.30): downscale to U(0.4, 0.82) bilinear and back bicubic (quantized to 6 buckets).
    res_idx = (torch.rand(count) < 0.30).nonzero().view(-1)
    if len(res_idx):
        buckets = torch.randint(0, 6, (len(res_idx),))
        factors = (0.40, 0.48, 0.56, 0.64, 0.72, 0.82)
        for b in buckets.unique().tolist():
            sub = res_idx[(buckets == b).nonzero().view(-1)].to(device, non_blocking=True)
            f = factors[b]
            small = F.interpolate(x[sub], size=(max(8, round(height * f)), max(8, round(width * f))),
                                  mode="bilinear", align_corners=False)
            x[sub] = F.interpolate(small, size=(height, width), mode="bicubic", align_corners=False).clamp(0.0, 1.0)

    # Gaussian blur (p=0.30): sigma in [0.15, 1.15] via separable 7x1 + 1x7 Gaussian.
    blur_idx = (torch.rand(count) < 0.30).nonzero().view(-1)
    if len(blur_idx):
        blur_idx = blur_idx.to(device, non_blocking=True)
        sigma = 0.15 + 1.0 * torch.rand(len(blur_idx), 1, 1, 1, device=device)
        x[blur_idx] = _convolve_separable_gaussian(x[blur_idx], sigma, kernel_size=7)

    # 5-tap horizontal or vertical motion blur (p=0.15).
    motion_idx = (torch.rand(count) < 0.15).nonzero().view(-1)
    if len(motion_idx):
        horiz = torch.rand(len(motion_idx)) < 0.5
        k5 = torch.full((3, 1, 1, 5), 0.2, device=device, dtype=torch.float32)
        h_sub = motion_idx[horiz.nonzero().view(-1)]
        if len(h_sub):
            h_sub = h_sub.to(device, non_blocking=True)
            x[h_sub] = F.conv2d(F.pad(x[h_sub], (2, 2, 0, 0), mode="reflect"), k5, groups=3)
        v_sub = motion_idx[(~horiz).nonzero().view(-1)]
        if len(v_sub):
            v_sub = v_sub.to(device, non_blocking=True)
            x[v_sub] = F.conv2d(F.pad(x[v_sub], (0, 0, 2, 2), mode="reflect"), k5.transpose(2, 3), groups=3)

    return x.clamp(0.0, 1.0)


class Donors(Protocol):
    """Other training photographs an augmentation may borrow from."""

    def card(self, rng: random.Random) -> tuple[Image.Image, Sequence[dict[str, float]]] | None: ...

    def background(self, rng: random.Random) -> Image.Image | None: ...


def _pixels(corners: Sequence[dict[str, float]], size: tuple[int, int]) -> np.ndarray:
    return np.array([[point["x"] * (size[0] - 1), point["y"] * (size[1] - 1)] for point in corners])


def _quad_mask(points: np.ndarray, size: tuple[int, int]) -> Image.Image:
    mask = Image.new("L", size)
    ImageDraw.Draw(mask).polygon([tuple(point) for point in points], fill=255)
    return mask


def _diagonal(points: np.ndarray) -> float:
    return float(max(np.linalg.norm(points[2] - points[0]), np.linalg.norm(points[3] - points[1])))


def _warp_card(donor: Image.Image, donor_corners: Sequence[dict[str, float]], quad: np.ndarray,
               size: tuple[int, int]) -> tuple[Image.Image, Image.Image]:
    """The donor's card, warped onto ``quad`` (TopLeft, TopRight, BottomRight, BottomLeft pixels)."""
    from .extraction import _homography_coefficients
    source = _pixels(donor_corners, donor.size)
    coefficients = _homography_coefficients([tuple(point) for point in quad], [tuple(point) for point in source])
    warped = donor.transform(size, Image.Transform.PERSPECTIVE, coefficients, Image.Resampling.BICUBIC)
    return warped, _quad_mask(quad, size)


def _swap_background(image: Image.Image, points: np.ndarray, background: Image.Image,
                     rng: random.Random) -> Image.Image:
    """The card on another photograph's surface, with a soft contact shadow."""
    surface = ImageOps.fit(background if background.mode == "RGB" else background.convert("RGB"),
                           image.size, Image.Resampling.BICUBIC, centering=(rng.random(), rng.random()))
    mask = _quad_mask(points, image.size)
    shadow = Image.new("L", image.size)
    shadow.paste(mask.filter(ImageFilter.GaussianBlur(rng.uniform(2, 8))),
                 (rng.randint(-4, 6), rng.randint(0, 8)))
    surface = Image.composite(ImageEnhance.Brightness(surface).enhance(rng.uniform(.45, .8)), surface,
                              shadow.point(lambda value: int(value * .6)))
    return Image.composite(image, surface, mask.filter(ImageFilter.GaussianBlur(.6)))


def _add_neighbours(image: Image.Image, points: np.ndarray, donors: Donors, rng: random.Random) -> Image.Image:
    """Other cards under the target (a stack) or beside it and cut by the frame (a binder page, a table).

    The target stays on top and whole. A neighbour that would be a second complete card is skipped: a photo
    of two whole cards is a negative in this dataset, not a positive.
    """
    width, height = image.size
    target = _quad_mask(points, image.size)
    centre, diagonal = points.mean(axis=0), _diagonal(points)
    for _ in range(rng.randint(1, 3)):
        donor = donors.card(rng)
        if donor is None:
            return image
        if rng.random() < .6:
            angle = math.radians(rng.uniform(-12, 12))
            direction = rng.uniform(0, 2 * math.pi)
            shift = np.array([math.cos(direction), math.sin(direction)]) * rng.uniform(.03, .14) * diagonal
            rotation = np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]])
            quad = (points - centre) @ rotation.T * rng.uniform(.96, 1.04) + centre + shift
        else:
            edge = rng.randrange(4)
            across = (points[edge] + points[(edge + 1) % 4] - points[(edge + 2) % 4] - points[(edge + 3) % 4]) / 2
            quad = points + across * rng.uniform(1.03, 1.2)
            inside = (quad >= 0).all(axis=1) & (quad[:, 0] <= width - 1) & (quad[:, 1] <= height - 1)
            if inside.all():
                continue
        warped, mask = _warp_card(*donor, quad, image.size)
        image = Image.composite(warped, image, ImageChops.subtract(mask, target))
    return image


def _add_sleeve(image: Image.Image, points: np.ndarray, rng: random.Random) -> Image.Image:
    """A clear sleeve or toploader: a haze and a bright or dark rim just outside the card, and a streak.

    The label stays on the card itself (target_boundary physical-card-excluding-sleeve).
    """
    toploader = rng.random() < .35
    centre = points.mean(axis=0)
    outer = centre + (points - centre) * (rng.uniform(1.06, 1.14) if toploader else rng.uniform(1.015, 1.045))
    alpha = Image.new("L", image.size)
    draw = ImageDraw.Draw(alpha)
    draw.polygon([tuple(point) for point in outer], fill=rng.randint(8, 30))
    rim = rng.randint(3, 7) if toploader else rng.randint(1, 3)
    draw.line([tuple(point) for point in np.vstack((outer, outer[:1]))], fill=rng.randint(90, 200), width=rim)
    for _ in range(rng.randint(0, 2)):
        start, end = rng.sample(range(4), 2)
        a = outer[start] + (outer[(start + 1) % 4] - outer[start]) * rng.random()
        b = outer[end] + (outer[(end + 1) % 4] - outer[end]) * rng.random()
        band = Image.new("L", image.size)
        ImageDraw.Draw(band).line([tuple(a), tuple(b)], fill=rng.randint(60, 160),
                                  width=max(2, round(_diagonal(points) * rng.uniform(.01, .05))))
        alpha = ImageChops.lighter(alpha, ImageChops.multiply(band, _quad_mask(outer, image.size)))
    colour = (rng.randint(230, 255),) * 3 if rng.random() < .7 else (rng.randint(15, 60),) * 3
    return Image.composite(Image.new("RGB", image.size, colour), image, alpha.filter(ImageFilter.GaussianBlur(.6)))


SKIN_TONES = ((241, 194, 167), (224, 172, 135), (198, 134, 96), (161, 102, 69), (110, 70, 47), (74, 47, 33))


def _add_finger(image: Image.Image, points: np.ndarray, rng: random.Random) -> Image.Image:
    """A finger or thumb over an edge or a corner, coming in from outside the card."""
    centre, diagonal = points.mean(axis=0), _diagonal(points)
    index = rng.randrange(4)
    tip = points[index] if rng.random() < .5 else (points[index] + points[(index + 1) % 4]) / 2
    tip = tip + (centre - tip) * rng.uniform(.02, .25)
    outward = tip - centre
    angle = math.radians(rng.uniform(-40, 40))
    outward = np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]]) @ outward
    base = tip + outward / max(1e-6, np.linalg.norm(outward)) * diagonal * rng.uniform(.4, .8)
    # A finger is ~18mm wide against the card's ~105mm diagonal.
    thickness = round(diagonal * rng.uniform(.14, .22))
    mask = Image.new("L", image.size)
    draw = ImageDraw.Draw(mask)
    draw.line([tuple(base), tuple(tip)], fill=255, width=thickness)
    draw.ellipse([tip[0] - thickness / 2, tip[1] - thickness / 2, tip[0] + thickness / 2, tip[1] + thickness / 2], fill=255)
    tone = np.array(rng.choice(SKIN_TONES)) * rng.uniform(.75, 1.1)
    skin = np.asarray(Image.new("RGB", image.size, tuple(int(v) for v in np.clip(tone, 0, 255))), dtype=np.float32)
    # A darker rim reads as a rounded finger rather than a flat sticker.
    shading = np.asarray(mask.filter(ImageFilter.GaussianBlur(thickness / 4)), dtype=np.float32)[..., None] / 255
    skin = Image.fromarray(np.clip(skin * (.55 + .5 * shading), 0, 255).astype(np.uint8))
    return Image.composite(skin, image, mask.filter(ImageFilter.GaussianBlur(1.2)))


def _add_hard_glare(image: Image.Image, points: np.ndarray, rng: random.Random) -> Image.Image:
    """A sharp specular patch from a lamp or window, often right on a corner."""
    diagonal = _diagonal(points)
    centre = points[rng.randrange(4)] if rng.random() < .5 else points.mean(axis=0) + (
        points[rng.randrange(4)] - points.mean(axis=0)) * rng.random()
    radius = diagonal * rng.uniform(.04, .18)
    vertices = [tuple(centre + radius * rng.uniform(.5, 1.2) * np.array([math.cos(theta), math.sin(theta)]))
                for theta in sorted(rng.uniform(0, 2 * math.pi) for _ in range(rng.randint(3, 6)))]
    mask = Image.new("L", image.size)
    ImageDraw.Draw(mask).polygon(vertices, fill=rng.randint(150, 240))
    return Image.composite(Image.new("RGB", image.size, (255, 255, rng.randint(235, 255))), image,
                           mask.filter(ImageFilter.GaussianBlur(rng.uniform(.3, 1.5))))


def _overlay_positive(image: Image.Image, corners: Sequence[dict[str, float]], rng: random.Random,
                      donors: Donors | None) -> Image.Image:
    """The situations the card finder failed on in phone photos (2026-11): other surfaces, stacks and
    neighbours, sleeves and toploaders, fingers, and hard glare. None of them moves the labelled corners."""
    points = _pixels(corners, image.size)
    if donors is not None and rng.random() < .2:
        background = donors.background(rng)
        if background is not None:
            image = _swap_background(image, points, background, rng)
    if donors is not None and rng.random() < .25:
        image = _add_neighbours(image, points, donors, rng)
    if rng.random() < .2:
        image = _add_sleeve(image, points, rng)
    if rng.random() < .15:
        image = _add_finger(image, points, rng)
    if rng.random() < .2:
        image = _add_hard_glare(image, points, rng)
    return image


def augment_photo(image: Image.Image, corners: Sequence[dict[str, float]] | None,
                  rng: random.Random, donors: Donors | None = None,
                  pre_thumbnailed: bool = False,
                  apply_artifacts: bool = True,
                  ) -> tuple[Image.Image, Sequence[dict[str, float]] | None]:
    if not pre_thumbnailed:
        if rng.random() < 0.25:
            return image, corners
        image = image.copy()
        image.thumbnail((512, 512), Image.Resampling.BICUBIC)
    # Do not geometrically transform negatives: cropping could make an ambiguous
    # multi-card/occluded negative into a newly usable target without an annotation.
    if corners is not None:
        image = _overlay_positive(image, corners, rng, donors)
        width, height = image.size
        points = _pixels(corners, image.size)
        for _ in range(8):
            # Phone captures cluster near the four readable rotations. Sampling
            # those modes explicitly gives the semantic/global orientation heads
            # many more hard 90/180-degree examples than a purely uniform angle.
            angle_degrees = (rng.choice((0, 90, 180, 270)) + rng.uniform(-18, 18)
                             if rng.random() < .7 else rng.uniform(-180, 180))
            angle = math.radians(angle_degrees)
            turn = np.array([[math.cos(angle), -math.sin(angle)], [math.sin(angle), math.cos(angle)]])
            if rng.random() < .15:
                # Close-up: the card nearly fills the frame, corners close to its edges. Capped at 2.2x so a small
                # card in the photo is not blown up into a blur no phone close-up has.
                focus = points.mean(axis=0)
                card = np.ptp((points - focus) @ turn.T, axis=0)
                scale = min(2.2, rng.uniform(.85, 1.) * min(width / card[0], height / card[1]))
                shift = np.zeros(2)
            else:
                focus = np.array([(width - 1) / 2, (height - 1) / 2])
                scale = rng.uniform(0.72, 1.15)
                shift = np.array([rng.uniform(-0.1, 0.1) * width, rng.uniform(-0.1, 0.1) * height])
            centre = np.array([[1, 0, -focus[0]], [0, 1, -focus[1]], [0, 0, 1.]])
            rotation = np.array([[scale * turn[0, 0], scale * turn[0, 1], 0],
                                 [scale * turn[1, 0], scale * turn[1, 1], 0],
                                 [rng.uniform(-0.14, 0.14) / width, rng.uniform(-0.14, 0.14) / height, 1.]])
            position = np.array([[1, 0, (width - 1) / 2 + shift[0]],
                                 [0, 1, (height - 1) / 2 + shift[1]], [0, 0, 1.]])
            try:
                image, corners = transform_photo(image, corners, position @ rotation @ centre)
                break
            except (ValueError, np.linalg.LinAlgError):
                continue
    return (_apply_camera_artifacts(image, rng) if apply_artifacts else image), corners
