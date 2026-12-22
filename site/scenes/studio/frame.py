"""Turns photographs of a whole Studio window into what the page loads. Only the frame around the place is touched up:
the window is made a little narrower, and the file path, account picture and update button are taken out.
python frame.py <photos folder> <Studio's content/fonts> <site/src/home/shots>"""
import sys, json, os
from concurrent.futures import ThreadPoolExecutor
from functools import cache
import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

src, fonts, out = sys.argv[1:4]
os.makedirs(out, exist_ok=True)
TITLE, BAR, STRIP, TAB, TEXT = (18, 18, 21), (25, 26, 31), (25, 26, 31), (32, 34, 39), (228, 228, 230)
title_font = ImageFont.truetype(f"{fonts}/BuilderSans-Regular.otf", 15)
tab_font = ImageFont.truetype(f"{fonts}/SourceSansPro-Regular.ttf", 14)
CUT, DEVICE = 150, 44


def frame(path, name, rows=None, view=None):
    """rows: two Explorer rows to leave out when the end of the tree matters. view: the place, when it comes from another photograph."""
    a = Image.open(f"{src}/{path}.png").convert("RGB"); W, H = a.size
    wide, D = W > 1300, W - 404
    if view:
        a.paste(view, (3, 196))
    b = Image.new("RGB", (W - CUT, H - DEVICE), BAR); w = b.width
    draw = ImageDraw.Draw(b)

    def row(y0, y1, *cols, to=None):
        x, y = 0, y0 if to is None else to
        for x0, x1 in cols:
            b.paste(a.crop((x0, y0, x1, y1)), (x, y)); x += x1 - x0
        assert x == w, (path, y0, x, w)

    # Title and menus.
    draw.rectangle((0, 0, w, 31), fill=TITLE)
    b.paste(a.crop((0, 0, 372, 32)), (0, 0)); b.paste(a.crop((W - 135, 0, W, 32)), (w - 135, 0))
    draw.text((384, 16), f"{name}.rbxl - Roblox Studio", TEXT, title_font, anchor="lm")
    # The row with the play controls, without the update button.
    blank = (300, 330)
    if not wide:
        row(32, 69, (0, 735), blank, (765, 785), (W - 265, W))
    elif a.getpixel((1022, 50))[2] > 200:
        row(32, 69, (0, 986), (W - 264, W))
    else:
        row(32, 69, (0, 1101), (1251, W))
    face(b, w - 20, 50)
    # Tools.
    row(69, 127, (0, 1050)) if not wide else row(69, 127, (0, 1226), (W - 24, W))
    # The open file's tab.
    b.paste(a.crop((0, 127, D, 152)), (0, 127))
    if a.getpixel((190, 140)) == TAB:
        line = a.crop((300, 127, 301, 152)).resize((200, 25)); b.paste(line, (0, 127))
        n = int(tab_font.getlength(name + ".rbxl"))
        draw.rectangle((0, 127, n + 42, 152), fill=TAB); draw.text((12, 139), name + ".rbxl", (200, 201, 206), tab_font, anchor="lm")
        b.paste(a.crop((170, 131, 184, 148)), (n + 18, 131))
    # The place, right under it.
    foot = H - 69
    b.paste(a.crop((0, 196, D, foot)), (0, 152))

    # Explorer and Properties.
    def dock(y0, y1, to, *cols):
        x = D
        for x0, x1 in cols:
            b.paste(a.crop((D + x0, y0, D + x1, y1)), (x, to)); x += x1 - x0
        assert x == w, (x, w)
    def heading(y0, y1, to):
        dock(y0, y1, to, (0, 4), (4, 5), *[(4, 5)] * 204, (359, 404))
        strip = a.crop((D + 6, y0 + 4, D + 355, y1 - 4)); box = strip.convert("L").point(lambda v: 255 if v > 70 else 0).getbbox()
        text = a.crop((D + 6 + box[0] - 1, y0 + 3, D + 6 + box[2] + 1, y1 - 3))
        text = text.crop((0, 0, min(text.width, 196), text.height))
        b.paste(text, (D + 4 + (200 - text.width) // 2, to + 3))
    rowcut = ((0, 184), (334, 404))
    split = next(y for y in range(300, H) if all(a.getpixel((D + 390, y + k)) == (53, 55, 65) for k in range(3)) and a.getpixel((D + 390, y + 4)) == TAB)
    heading(127, 152, 127)
    if rows:
        dock(152, rows, 152, *rowcut); dock(rows + 40, split - 4, rows, *rowcut)
    else:
        dock(152, split - DEVICE, 152, *rowcut)
    end = split - DEVICE
    dock(split, split + 4, end, *rowcut)
    heading(split + 4, split + 27, end + 4)
    dock(split + 27, split + 50, end + 27, *rowcut)
    dock(split + 50, foot, end + 50, (0, 142), (194, 292), (390, 404))
    # Command bar and status.
    row(foot, H, (0, 600), (750, W), to=foot - DEVICE)
    return b


def face(b, x, y):
    """A blank account picture."""
    big = Image.new("RGB", (128, 128), (58, 60, 70)); d = ImageDraw.Draw(big)
    d.ellipse((44, 26, 84, 66), fill=(178, 181, 190)); d.ellipse((22, 76, 106, 170), fill=(178, 181, 190))
    mask = Image.new("L", (128, 128)); ImageDraw.Draw(mask).ellipse((2, 2, 125, 125), fill=255)
    ImageDraw.Draw(b).rectangle((x - 13, y - 13, x + 13, y + 13), fill=BAR)
    b.paste(big.resize((24, 24), Image.LANCZOS), (x - 12, y - 12), mask.resize((24, 24), Image.LANCZOS))


def place_of(path):
    a = Image.open(f"{src}/{path}.png").convert("RGB")
    return a.crop((3, 196, a.width - 410, 616))


top = Image.open(f"{src}/play/060.png").convert("RGB")


@cache
def played(path):
    """A photograph of the obby inside the window Studio shows during a playtest, with the game's own buttons."""
    view = place_of(path)
    # The buttons in the corner, and clear sky where Edit mode has its view cube.
    for box, r in (((19, 208, 63, 252), 22), ((71, 208, 123, 252), 22), ((886, 222, 966, 316), 0)):
        x0, y0, x1, y1 = box; mask = Image.new("L", ((x1 - x0) * 4, (y1 - y0) * 4)); d = ImageDraw.Draw(mask)
        d.rounded_rectangle((2, 2, mask.width - 3, mask.height - 3), r * 4, fill=255) if r else d.rectangle((24, 24, mask.width - 25, mask.height - 25), fill=255)
        mask = mask.resize((x1 - x0, y1 - y0), Image.LANCZOS)
        view.paste(top.crop(box), (x0 - 3, y0 - 196), mask if r else mask.filter(ImageFilter.GaussianBlur(3)))
    b = frame("play/060", "Obby", view=view)
    ImageDraw.Draw(b).rectangle((1, 151, 991, 573), outline=(51, 95, 255), width=2)
    return b


def changed(a, b, regions, cell=12, least=14):
    """Boxes around what differs inside the regions, one for each separate change."""
    m = (np.abs(np.asarray(a).astype(int) - np.asarray(b)).max(2) > least)
    keep = np.zeros_like(m)
    for x0, y0, x1, y1 in regions:
        keep[y0:y1, x0:x1] = True
    m &= keep
    h, w = -(-m.shape[0] // cell), -(-m.shape[1] // cell)
    full = np.zeros((h * cell, w * cell), bool); full[:m.shape[0], :m.shape[1]] = m
    cells = {(int(x), int(y)) for y, x in zip(*np.nonzero(full.reshape(h, cell, w, cell).sum((1, 3)) > 1))}
    boxes = []
    while cells:
        todo, group = [cells.pop()], []
        while todo:
            x, y = todo.pop(); group.append((x, y))
            for n in [(x + i, y + j) for i in (-2, -1, 0, 1, 2) for j in (-2, -1, 0, 1, 2)]:
                if n in cells:
                    cells.remove(n); todo.append(n)
        xs, ys = zip(*group)
        boxes.append((max(0, min(xs) * cell - 4), max(0, min(ys) * cell - 4), min(a.width, max(xs) * cell + cell + 4), min(a.height, max(ys) * cell + cell + 4)))
    return boxes


class Sheet:
    def __init__(self, name, width):
        self.name, self.width, self.items, self.seen = name, width, [], {}

    def add(self, im, base, regions):
        """Keeps the parts of im that differ from base and returns [x, y in the sheet, w, h, x, y in the window] for each."""
        return [self.piece(im, box) for box in changed(im, base, regions)]

    def piece(self, im, box):
        part = im.crop(box); key = (box, part.tobytes())
        if key not in self.seen:
            w, h = part.size
            part = part.convert("RGBA"); mask = Image.new("L", (w, h)); mask.paste(255, (2, 2, w - 2, h - 2)); part.putalpha(mask.filter(ImageFilter.GaussianBlur(1)))
            self.seen[key] = at = [0, 0, w, h, box[0], box[1]]
            self.items.append((part, at))
        return self.seen[key]

    def save(self):
        x = y = tall = 0
        for part, at in sorted(self.items, key=lambda i: -i[0].height):
            if x + part.width > self.width:
                x, y, tall = 0, y + tall, 0
            at[0], at[1] = x, y; x += part.width; tall = max(tall, part.height)
        im = Image.new("RGBA", (self.width, y + tall))
        for part, at in self.items:
            im.paste(part, tuple(at[:2]))
        assert im.height < 16000
        im.save(f"{out}/{self.name}.webp", quality=78, method=6)


def save(im, name, q=82):
    im.save(f"{out}/{name}.webp", quality=q, method=6)


def narrow(place=()):
    return [(0, 69, 1050, 127), (798, 127, 1050, 698), *([place] if place else [])]


shots = {}
save(frame("stills/000", "Lobby"), "lobby"); save(frame("stills/001", "Arena"), "arena")

# The shop: Products selected at 99, then 149, then the crate moved along the counter.
s = Sheet("shop-sheet", 2000)
shop = [frame(f"shop/{n:03}", "Shop", rows=462) for n in range(2, 18)]
save(shop[0], "shop-crate"); save(shop[1], "shop")
stall = narrow((170, 180, 640, 560))
shots["shop"] = dict(w=1050, h=768, start=[], price=s.add(shop[2], shop[1], stall), move=[s.add(f, shop[1], stall) for f in shop[3:]])

# The lobby's door in every state the tasks can leave it.
d = Sheet("door-sheet", 2000)
door = {n: frame(f"door/{n:03}", "Lobby") for n in range(20, 34)}
save(door[21], "door")
hall = narrow((3, 152, 790, 696))
states = {}
for key, plate, numbers in (("00", 21, dict(door=20, none=21, open=22)), ("01", 24, dict(door=23, none=24, lamp=25, open=26)), ("10", 28, dict(door=27, none=28, open=29)), ("11", 31, dict(door=30, none=31, lamp=32, open=33))):
    under = [] if plate == 21 else [d.piece(door[plate], (3, 152, 790, 696)), *d.add(door[plate], door[21], narrow())]
    states[key] = {k: under + (d.add(door[n], door[plate], hall) if n != plate else []) for k, n in numbers.items()}
shots["door"] = dict(w=1050, h=768, states=states)

# The obby. The window changes when it plays, so there are two pictures to start from.
o = Sheet("obby-sheet", 2400)
far, near = frame("obby/040", "Obby"), frame("obby/048", "Obby")
play_far, play_near = played("obby/040"), played("obby/048")
save(far, "obby"); save(play_far, "obby-play")
wide, pad = [(0, 69, 1250, 127), (998, 127, 1250, 574)], (520, 180, 790, 500)
gap = (560, 330, 712, 400)


def person(x, y):
    """Where the player is on screen, a little room included, for the camera the obby is photographed with."""
    eye, look = np.array([15, 11, 44.0]), np.array([23.2, 1.6, 0])
    f = (look - eye) / np.linalg.norm(look - eye); r = np.cross(f, [0, 1, 0]); r /= np.linalg.norm(r); u = np.cross(r, f)
    ps = []
    for dx in (-3, 3):
        for dy in (-0.6, 6.4):
            v = np.array([x + dx, y + dy, 0]) - eye; k = 210 / np.tan(np.radians(20)) / (v @ f)
            ps.append((3 + 493.5 + (v @ r) * k, 152 + 210 - (v @ u) * k))
    xs, ys = zip(*ps)
    return tuple(int(v) for v in (max(3, min(xs)), max(152, min(ys)), min(989, max(xs)), min(571, max(ys))))


def path(pad3, fails):
    """Build.run in Build.luau: where the player is in each photograph."""
    pads = [(0, 4, .25), (12, 2.5, .6), (22.5, 2.5, 1.2), (pad3, 2.5, 1.7), (46.5, 4.5, 2.2)]; at, x, dt = [(-1.2, .25)], -1.2, 1 / 14
    for i, (px, half, z) in enumerate(pads):
        edge = 47 if i == 4 else px + half - .35
        while x < edge:
            at.append((x, z)); x += 16 * dt
        if i == 4:
            break
        air, front, z1 = 0, pads[i + 1][0] - pads[i + 1][1], pads[i + 1][2]
        while True:
            air += dt; x += 16 * dt; y = z + 50 * air - 98.1 * air * air
            if y <= z1 and 50 - 196.2 * air < 0:
                if x > front - .4 and not (fails and i == 2):
                    break
                if y < -24:
                    return at
                x = min(x, front - .6)
            at.append((x, y))
    return at + [(47, 2.2)] * 6


def run(tag, first, plate, under, spots):
    frames = []
    for k, spot in enumerate(spots):
        box = person(*spot)
        frames.append(under + ([o.piece(played(f"{tag}/{first + k:03}"), box)] if box[3] - box[1] > 6 else []))
    return frames


moved = [o.piece(play_near, gap)]
fails, wins = path(36.4, True), path(34.4, False)
print("frames", len(fails), len(os.listdir(f"{src}/fail")), len(wins), len(os.listdir(f"{src}/win")))
shots["obby"] = dict(w=1250, h=644, far=[], move=[o.add(frame(f"obby/{n:03}", "Obby"), far, wide + [pad]) for n in range(41, 48)], near=o.add(near, far, [gap]),
    playFar=[], playNear=moved, fail=run("fail", 60, play_far, [], fails), win=run("win", 100, play_near, moved, wins))
f, w = len(fails), len(wins)
for k, (tag, first, spots, i) in enumerate((("fail", 60, fails, int(f * .3)), ("fail", 60, fails, int(f * .66)), ("fail", 60, fails, f - 5), ("win", 100, wins, int(w * .3)), ("win", 100, wins, int(w * .62)), ("win", 100, wins, w - 1))):
    # Close to the player, so the storyboard tells the run apart.
    x0, y0, x1, y1 = person(*spots[i]); left = min(max(3, (x0 + x1) // 2 - 180), 989 - 360); up = min(max(154, (y0 + y1) // 2 - 101), 571 - 202)
    played(f"{tag}/{first + i:03}").crop((left, up, left + 360, up + 202)).save(f"{out}/film-{k}.webp", quality=78, method=6)
with ThreadPoolExecutor(3) as pool:
    list(pool.map(Sheet.save, (s, d, o)))
json.dump(shots, open(f"{out}/shots.json", "w"), separators=(",", ":"))
print({n: os.path.getsize(f"{out}/{n}") // 1024 for n in sorted(os.listdir(out))})
