"""Рисует иконку ScanToPdf (assets/icon.png и assets/icon.ico)."""
from PIL import Image, ImageDraw, ImageFilter
import os

HERE = os.path.dirname(os.path.abspath(__file__))
S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

# Градиентный фон
bg = Image.new("RGBA", (S, S))
px = bg.load()
for y in range(S):
    for x in range(S):
        t = (x * 0.35 + y * 0.65) / S
        r = int(52 + (18 - 52) * t)
        g = int(138 + (72 - 138) * t)
        b = int(255 + (210 - 255) * t)
        px[x, y] = (r, g, b, 255)

mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle((28, 28, S - 28, S - 28), radius=210, fill=255)
img.paste(bg, (0, 0), mask)

d = ImageDraw.Draw(img, "RGBA")

# Мягкое свечение сверху
glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
gd = ImageDraw.Draw(glow)
gd.ellipse((-180, -360, 760, 500), fill=(120, 205, 255, 95))
glow = glow.filter(ImageFilter.GaussianBlur(110))
img.alpha_composite(Image.composite(glow, Image.new("RGBA", (S, S), (0, 0, 0, 0)), mask))

d = ImageDraw.Draw(img, "RGBA")

# Тень под листами
shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
sd = ImageDraw.Draw(shadow)
sd.rounded_rectangle((300, 205, 764, 830), radius=42, fill=(4, 24, 78, 150))
shadow = shadow.filter(ImageFilter.GaussianBlur(28))
img.alpha_composite(shadow)

# Задний лист
d.rounded_rectangle((362, 172, 768, 786), radius=40, fill=(170, 214, 255, 235))
# Передний лист с загнутым уголком
paper = Image.new("RGBA", (S, S), (0, 0, 0, 0))
pd = ImageDraw.Draw(paper)
fold = 120
left, top, right, bottom = 250, 210, 690, 826
pd.rounded_rectangle((left, top, right, bottom), radius=38, fill=(255, 255, 255, 255))
img.alpha_composite(paper)
d = ImageDraw.Draw(img, "RGBA")
# Загнутый уголок
d.polygon([(right - fold, top), (right, top + fold), (right - fold, top + fold)], fill=(208, 228, 255, 255))
d.line([(right - fold, top + 2), (right - fold, top + fold), (right - 2, top + fold)], fill=(160, 195, 245, 255), width=8, joint="curve")

# Строки текста на листе
line_color = (164, 190, 232, 255)
for i, (y, w) in enumerate([(336, 300), (410, 236)]):
    d.rounded_rectangle((316, y, 316 + w, y + 26), radius=13, fill=line_color)
for i, (y, w) in enumerate([(628, 300), (692, 238), (756, 150)]):
    d.rounded_rectangle((316, y, 316 + w, y + 26), radius=13, fill=line_color)

# Светящаяся линия сканирования
beam_y = 540
beam_glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
bd = ImageDraw.Draw(beam_glow)
bd.rounded_rectangle((124, beam_y - 42, 900, beam_y + 42), radius=42, fill=(64, 224, 255, 150))
beam_glow = beam_glow.filter(ImageFilter.GaussianBlur(34))
img.alpha_composite(beam_glow)
d = ImageDraw.Draw(img, "RGBA")
d.rounded_rectangle((140, beam_y - 17, 884, beam_y + 17), radius=17, fill=(126, 240, 255, 255))
d.rounded_rectangle((172, beam_y - 6, 852, beam_y + 6), radius=6, fill=(240, 253, 255, 255))

# Маркеры-уголки сканирования
corner = (255, 255, 255, 235)
w = 16
for (cx, cy, sx, sy) in [(130, 150, 1, 1), (894, 150, -1, 1), (130, 874, 1, -1), (894, 874, -1, -1)]:
    d.line([(cx, cy + sy * 66), (cx, cy), (cx + sx * 66, cy)], fill=corner, width=w, joint="curve")
    r = w // 2
    for (x, y) in [(cx, cy + sy * 66), (cx, cy), (cx + sx * 66, cy)]:
        d.ellipse((x - r, y - r, x + r, y + r), fill=corner)

img = img.resize((256, 256), Image.LANCZOS)
img.save(os.path.join(HERE, "icon.png"))
img.save(
    os.path.join(HERE, "icon.ico"),
    format="ICO",
    sizes=[(256, 256), (128, 128), (64, 64), (48, 48), (32, 32), (16, 16)],
)
print("icon written")
