# Usage: python assets/make_icon.py assets   (needs Pillow)
# Draws the SpaceZip icon: a planet with a ring in deep space.
import random, math, sys
from PIL import Image, ImageDraw, ImageFilter
out = sys.argv[1]
S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
# Rounded square with a vertical space gradient.
bg = Image.new("RGBA", (S, S))
d = ImageDraw.Draw(bg)
for y in range(S):
    t = y / S
    c = (int(18 + 20 * t), int(14 + 8 * t), int(48 + 30 * (1 - t)), 255)
    d.line([(0, y), (S, y)], fill=c)
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle([0, 0, S - 1, S - 1], radius=220, fill=255)
img.paste(bg, (0, 0), mask)
# Nebula glow.
neb = Image.new("RGBA", (S, S), (0, 0, 0, 0))
nd = ImageDraw.Draw(neb)
nd.ellipse([80, 520, 700, 1000], fill=(120, 40, 160, 90))
nd.ellipse([500, 60, 980, 460], fill=(30, 90, 170, 80))
neb = neb.filter(ImageFilter.GaussianBlur(120))
img = Image.alpha_composite(img, Image.composite(neb, Image.new("RGBA", (S, S)), mask))
# Stars.
random.seed(7)
st = ImageDraw.Draw(img)
for _ in range(70):
    x, y = random.randint(60, S - 60), random.randint(60, S - 60)
    r = random.choice([3, 3, 4, 5, 7])
    a = random.randint(140, 255)
    st.ellipse([x - r, y - r, x + r, y + r], fill=(255, 255, 255, a))
cx, cy, R = 512, 520, 250
def ring(draw, front):
    # Ellipse ring split in a back half and a front half.
    bbox = [cx - 430, cy - 120, cx + 430, cy + 120]
    start, end = (180, 360) if not front else (0, 180)
    draw.arc(bbox, start, end, fill=(255, 196, 92, 255), width=46)
    draw.arc([b + (8 if i < 2 else -8) for i, b in enumerate(bbox)], start, end, fill=(255, 236, 170, 255), width=10)
layer = Image.new("RGBA", (S, S), (0, 0, 0, 0))
ring(ImageDraw.Draw(layer), False)
# Planet with a gradient and shadow.
pl = Image.new("RGBA", (S, S), (0, 0, 0, 0))
pd = ImageDraw.Draw(pl)
for i in range(R, 0, -2):
    t = i / R
    c = (int(40 + 60 * (1 - t)), int(170 + 70 * (1 - t)), int(220 + 30 * (1 - t)), 255)
    ox, oy = int(-70 * (1 - t)), int(-70 * (1 - t))
    pd.ellipse([cx - i + ox, cy - i + oy, cx + i + ox, cy + i + oy], fill=c)
pmask = Image.new("L", (S, S), 0)
ImageDraw.Draw(pmask).ellipse([cx - R, cy - R, cx + R, cy + R], fill=255)
shade = Image.new("RGBA", (S, S), (0, 0, 0, 0))
ImageDraw.Draw(shade).ellipse([cx - R + 120, cy - R + 140, cx + R + 220, cy + R + 220], fill=(10, 10, 40, 150))
shade = shade.filter(ImageFilter.GaussianBlur(40))
pl = Image.alpha_composite(pl, shade)
# Zipper teeth across the planet: the archive opening up.
zd = ImageDraw.Draw(pl)
for k in range(-4, 5):
    y = cy + k * 44
    w = 34
    off = 18 if k % 2 else -18
    zd.rounded_rectangle([cx + off - w // 2, y - 14, cx + off + w // 2, y + 14], radius=6, fill=(245, 245, 255, 235))
layer.alpha_composite(Image.composite(pl, Image.new("RGBA", (S, S)), pmask))
ring(ImageDraw.Draw(layer), True)
glow = layer.filter(ImageFilter.GaussianBlur(30))
img = Image.alpha_composite(img, Image.composite(glow, Image.new("RGBA", (S, S)), mask))
img = Image.alpha_composite(img, layer)
img.save(out + "/spacezip.png")
img.resize((256, 256), Image.LANCZOS).save(out + "/logo.png")
img.save(out + "/spacezip.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
