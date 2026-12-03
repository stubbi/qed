import sys, os
from PIL import Image
src, out = sys.argv[1], sys.argv[2]
seg = int(sys.argv[3]) if len(sys.argv) > 3 else 1500
cols = int(sys.argv[4]) if len(sys.argv) > 4 else 4
im = Image.open(src).convert("RGB")
w, h = im.size
parts = [im.crop((0, y, w, min(h, y + seg))) for y in range(0, h, seg)]
base = os.path.splitext(os.path.basename(src))[0]
for gi in range(0, len(parts), cols):
    group = parts[gi:gi + cols]
    canvas = Image.new("RGB", (w * len(group) + 10 * (len(group) - 1), seg), (255, 0, 255))
    for i, p in enumerate(group):
        canvas.paste(p, (i * (w + 10), 0))
    canvas.save(os.path.join(out, f"{base}_{gi // cols}.png"))
    print(os.path.join(out, f"{base}_{gi // cols}.png"))
