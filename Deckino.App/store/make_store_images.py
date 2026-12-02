"""Builds the Play Store phone images (store/play-shot-*.png) from emulator screenshots in store/raw and card
images in store/raw/art. Each image has its own layout; they share the brand colours and fonts.

python store/make_store_images.py   (from Deckino.App)
"""
import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter, ImageFont, ImageEnhance

HERE = Path(__file__).parent
RAW, ART = HERE / "raw", HERE / "raw" / "art"
FONTS = HERE.parent / "node_modules/@expo-google-fonts"
TITLE = str(FONTS / "bricolage-grotesque/800ExtraBold/BricolageGrotesque_800ExtraBold.ttf")
BODY = str(FONTS / "lexend/400Regular/Lexend_400Regular.ttf")
BOLD = str(FONTS / "lexend/700Bold/Lexend_700Bold.ttf")

S = 2                      # drawn at 2x, scaled down for smooth edges
W, H = 1440 * S, 2560 * S  # 9:16
PURPLE, DEEP, VIOLET, LAVENDER = (121, 17, 203), (68, 7, 128), (176, 89, 255), (199, 155, 242)
BG, SUCCESS, WARNING, MUTED = (11, 6, 16), (91, 227, 161), (242, 210, 122), (214, 200, 235)


def px(v): return round(v * S)


def font(path, size): return ImageFont.truetype(path, px(size))


def vertical(top, bottom, size=(W, H)):
    strip = Image.new("RGB", (1, 256))
    for y in range(256):
        strip.putpixel((0, y), tuple(round(a + (b - a) * y / 255) for a, b in zip(top, bottom)))
    return strip.resize(size, Image.BICUBIC)


def glow(img, box, color, strength, blur):
    m = Image.new("L", img.size, 0)
    ImageDraw.Draw(m).ellipse([px(v) for v in box], fill=strength)
    img.paste(Image.new("RGB", img.size, color), (0, 0), m.filter(ImageFilter.GaussianBlur(px(blur))))


def rounded(im, radius):
    m = Image.new("L", im.size, 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, im.width - 1, im.height - 1), radius, fill=255)
    out = im.convert("RGBA")
    out.putalpha(m)
    return out


def phone(raw, width):
    """A modern phone (metal edge, black bezel, punch-hole camera) showing the screenshot, as RGBA."""
    shot = Image.open(RAW / raw).convert("RGB")
    bezel, edge = px(width * 0.026), px(width * 0.006)
    sw = px(width) - 2 * (bezel + edge)
    sh = round(sw * shot.height / shot.width)
    pw, ph = sw + 2 * (bezel + edge), sh + 2 * (bezel + edge)
    r = px(width * 0.14)
    body = Image.new("RGBA", (pw, ph), (0, 0, 0, 0))
    d = ImageDraw.Draw(body)
    d.rounded_rectangle((0, 0, pw - 1, ph - 1), r, fill=(78, 72, 92))
    d.rounded_rectangle((edge, edge, pw - edge - 1, ph - edge - 1), r - edge, fill=(8, 8, 10))
    body.alpha_composite(rounded(shot.resize((sw, sh), Image.LANCZOS), r - edge - bezel), (bezel + edge, bezel + edge))
    cx, cy, cr = pw // 2, bezel + edge + round(sh * 0.017), round(sw * 0.017)
    d.ellipse((cx - cr, cy - cr, cx + cr, cy + cr), fill=(4, 4, 6))
    return body


def card(name, width):
    im = Image.open(ART / name).convert("RGB")
    w = px(width)
    im = im.resize((w, round(w * im.height / im.width)), Image.LANCZOS)
    return rounded(im, round(w * 0.047))


def place(canvas, im, cx, cy, angle=0, shadow=0.6, blur=30, drop=24):
    """Pastes an RGBA element centred on (cx, cy) in 1x units, rotated, with a soft drop shadow."""
    if angle:
        im = im.rotate(angle, Image.BICUBIC, expand=True)
    x, y = px(cx) - im.width // 2, px(cy) - im.height // 2
    if shadow:
        a = im.getchannel("A").point(lambda v: round(v * shadow))
        sh = Image.new("L", canvas.size, 0)
        sh.paste(a, (x, y + px(drop)))
        canvas.paste((0, 0, 0), (0, 0), sh.filter(ImageFilter.GaussianBlur(px(blur))))
    canvas.paste(im, (x, y), im)


def text(canvas, xy, s, f, fill="white", anchor="la", align="left", spacing=4, shadow=False):
    d = ImageDraw.Draw(canvas)
    xy = (px(xy[0]), px(xy[1]))
    if shadow:
        layer = Image.new("L", canvas.size, 0)
        ImageDraw.Draw(layer).multiline_text(xy, s, font=f, fill=200, anchor=anchor, align=align, spacing=px(spacing))
        canvas.paste((0, 0, 0), (0, 0), layer.filter(ImageFilter.GaussianBlur(px(18))))
    d.multiline_text(xy, s, font=f, fill=fill, anchor=anchor, align=align, spacing=px(spacing))


def pill(label, f, fg, bg, pad=(34, 18), icon=None, border=None):
    """A rounded chip; icon 'up' draws a rising arrow before the label."""
    tw = f.getbbox(label)[2]
    th = f.getbbox("Hg")[3]
    iw = px(f.size / S * 0.9) if icon else 0
    gap = px(14) if icon else 0
    w, h = tw + iw + gap + 2 * px(pad[0]), th + 2 * px(pad[1])
    im = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    d.rounded_rectangle((0, 0, w - 1, h - 1), h // 2, fill=bg, outline=border, width=px(2) if border else 0)
    x = px(pad[0])
    if icon == "up":
        s, cy = iw, h // 2
        pts = [(x, cy + s * 0.35), (x + s * 0.4, cy - s * 0.05), (x + s * 0.6, cy + s * 0.15), (x + s, cy - s * 0.35)]
        d.line(pts, fill=fg, width=px(6), joint="curve")
        d.polygon([(x + s, cy - s * 0.42), (x + s * 0.62, cy - s * 0.42), (x + s, cy - s * 0.04)], fill=fg)
        x += iw + gap
    d.text((x, h // 2), label, font=f, fill=fg, anchor="lm")
    return im


# 1. Collection value: a rising chart behind a tilted phone, the week's gain floating beside it.
def shot_value():
    img = vertical((26, 9, 44), BG)
    glow(img, (700, 900, 1700, 2300), PURPLE, 170, 260)
    glow(img, (-300, 1700, 600, 2700), (40, 120, 90), 90, 220)
    # rising price line across the whole image
    pts, n = [], 40
    for i in range(n + 1):
        t = i / n
        y = 2420 - 1900 * (t ** 1.35) + 55 * math.sin(t * 14) * (1 - t)
        pts.append((px(-40 + t * 1540), px(y)))
    area = Image.new("L", img.size, 0)
    ImageDraw.Draw(area).polygon(pts + [(px(1500), px(2600)), (px(-40), px(2600))], fill=70)
    img.paste(vertical(VIOLET, BG), (0, 0), area)
    line = Image.new("L", img.size, 0)
    ImageDraw.Draw(line).line(pts, fill=255, width=px(10), joint="curve")
    img.paste(VIOLET, (0, 0), line.filter(ImageFilter.GaussianBlur(px(22))))
    img.paste((222, 190, 255), (0, 0), line)

    text(img, (110, 170), "Know what\nyour cards\nare worth", font(TITLE, 132), spacing=0)
    text(img, (114, 640), "Your collection's value and\nthis week's biggest movers.", font(BODY, 46), fill=MUTED, spacing=14)
    place(img, phone("02-home.png", 860), 900, 1720, angle=-7, shadow=0.8, blur=50, drop=40)
    place(img, pill("+$96.85 this week", font(BOLD, 50), SUCCESS, (14, 40, 32, 240), icon="up", border=(91, 227, 161, 120)),
          360, 960, angle=-4, shadow=0.7, blur=26)
    return img


# 2. Binders: a vivid brand-gradient page with real cards fanned out of the binder.
def shot_binders():
    img = vertical(PURPLE, DEEP)
    glow(img, (-400, -400, 900, 700), (190, 120, 255), 120, 260)
    glow(img, (700, 1800, 1900, 2900), (20, 4, 40), 220, 260)
    dots = Image.new("L", img.size, 0)  # a faint dot grid, like binder sleeves
    d = ImageDraw.Draw(dots)
    for gx in range(0, 1440, 48):
        for gy in range(0, 2560, 48):
            d.ellipse((px(gx), px(gy), px(gx + 5), px(gy + 5)), fill=34)
    img.paste((255, 255, 255), (0, 0), dots)

    text(img, (720, 150), "Sort your cards\ninto binders", font(TITLE, 120), anchor="ma", align="center", spacing=2)
    text(img, (720, 450), "Like the ones on your shelf,\nwith a price on every card.", font(BODY, 46),
         fill=(236, 222, 255), anchor="ma", align="center", spacing=14)
    place(img, phone("06-binder.png", 800), 900, 1660, angle=6, shadow=0.75, blur=50, drop=40)
    for name, cx, cy, ang in [("Mox_Diamond_v10_10.jpg", 210, 1660, 22), ("Gaeas_Cradle_usg_321.jpg", 300, 1880, 11),
                              ("Ragavan_Nimble_Pilferer_h2r_11.jpg", 400, 2110, -2), ("The_One_Ring_hoc_44.jpg", 330, 2350, -15)]:
        place(img, card(name, 430), cx, cy, angle=ang, shadow=0.7, blur=28, drop=26)
    return img


# 3. Decks: the commander's art fills the page, the phone rises out of the bottom edge.
def shot_decks():
    art = Image.open(ART / "The_Ur-Dragon_cmm_1065_art.jpg").convert("RGB")
    h = px(1700)
    art = art.resize((round(h * art.width / art.height), h), Image.LANCZOS)
    art = art.crop(((art.width - W) // 2 + px(80), 0, (art.width - W) // 2 + px(80) + W, h))
    art = ImageEnhance.Brightness(art.filter(ImageFilter.GaussianBlur(px(3)))).enhance(0.62)
    img = Image.new("RGB", (W, H), BG)
    img.paste(art, (0, 0))
    fade = vertical((0, 0, 0), (255, 255, 255), (W, h)).convert("L")
    fade = fade.point(lambda v: round(255 * max(0, (v / 255 - 0.25) / 0.75) ** 1.3))
    img.paste(Image.new("RGB", (W, h), BG), (0, 0), fade)
    top = vertical((255, 255, 255), (0, 0, 0), (W, px(700))).convert("L").point(lambda v: round(v * 0.55))
    img.paste(Image.new("RGB", (W, px(700)), (12, 4, 22)), (0, 0), top)
    glow(img, (200, 1500, 1240, 2800), PURPLE, 150, 240)

    text(img, (720, 160), "Build decks from\nwhat you own", font(TITLE, 124), anchor="ma", align="center", spacing=2, shadow=True)
    text(img, (720, 470), "See what's missing and add it\nto your wishlist in one tap.", font(BODY, 46),
         fill=(240, 228, 255), anchor="ma", align="center", spacing=14, shadow=True)
    ph = phone("05-deck.png", 1000)
    place(img, ph, 720, 760 + ph.height / S / 2, shadow=0.85, blur=60, drop=30)
    place(img, pill("100 cards  ·  Legal", font(BOLD, 42), (8, 30, 20), SUCCESS, pad=(36, 18)),
          1180, 830, angle=-6, shadow=0.6, blur=20)
    return img


# 4. Printings: the phone up top, other printings of the card fanned behind it with their prices.
def shot_printings():
    img = vertical((14, 7, 24), (24, 8, 40))
    glow(img, (220, 200, 1220, 1900), (150, 90, 20), 110, 260)
    glow(img, (100, 900, 1340, 2300), PURPLE, 150, 260)
    for name, price, cx, cy, ang in [("Chrome_Mox_mrd_152.jpg", "$163.72", 190, 1000, 16),
                                     ("Chrome_Mox_mps_9.jpg", "$971.02", 1250, 1000, -16),
                                     ("Chrome_Mox_2xm_358.jpg", "$184.43", 300, 1420, 7),
                                     ("Chrome_Mox_spg_102.jpg", "$481.69", 1140, 1420, -7)]:
        place(img, card(name, 440), cx, cy, angle=ang, shadow=0.7, blur=30)
    place(img, phone("08-details.png", 740), 720, 1050, shadow=0.85, blur=55, drop=36)
    for price, cx, cy, ang in [("$163.72", 170, 1330, 16), ("$971.02", 1270, 1330, -16),
                               ("$184.43", 250, 1760, 7), ("$481.69", 1190, 1760, -7)]:
        place(img, pill(price, font(BOLD, 44), (12, 6, 18), WARNING, pad=(30, 16)), cx, cy, angle=ang, shadow=0.6, blur=18)

    text(img, (720, 2080), "Every printing,\nevery price", font(TITLE, 124), anchor="ma", align="center", spacing=2)
    text(img, (720, 2380), "Flip through every version of a card.", font(BODY, 46), fill=MUTED, anchor="ma")
    return img


SHOTS = [shot_value, shot_binders, shot_decks, shot_printings]

if __name__ == "__main__":
    for i, make in enumerate(SHOTS, 1):
        out = HERE / f"play-shot-{i}.png"
        make().resize((W // S, H // S), Image.LANCZOS).save(out, optimize=True)
        print(out, f"{out.stat().st_size / 1e6:.1f} MB")
