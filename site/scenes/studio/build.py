"""Writes the demo places as data Roblox Studio builds from (build.luau). x right, y away from the camera, z up, in studs.
python build.py <out folder>"""
import json, math, random, sys, os

parts, trees, lights, texts, meta = [], [], [], [], {}
group = [""]
rnd = random.Random(7)


def G(path):
    group[0] = path


def mat(rx, ry, rz):
    a, b, c = (math.radians(v) for v in (rx, ry, rz))
    ca, sa, cb, sb, cc, sc = math.cos(a), math.sin(a), math.cos(b), math.sin(b), math.cos(c), math.sin(c)
    r = [[cc * cb, cc * sb * sa - sc * ca, cc * sb * ca + sc * sa], [sc * cb, sc * sb * sa + cc * ca, sc * sb * ca - cc * sa], [-sb, cb * sa, cb * ca]]
    B = [[1, 0, 0], [0, 0, 1], [0, -1, 0]]
    m = lambda p, q: [[sum(p[i][k] * q[k][j] for k in range(3)) for j in range(3)] for i in range(3)]
    return m(m(B, r), [[B[j][i] for j in range(3)] for i in range(3)])


V = lambda at: [round(at[0], 3), round(at[2], 3), round(-at[1], 3)]


def part(size, at, color, material="SmoothPlastic", rot=(0, 0, 0), name="Part", shape=None, **more):
    r = mat(*rot)
    s = [size[0], size[2], size[1]]
    if shape == "Cylinder":  # Roblox's cylinders lie along X
        r = [[r[i][1], -r[i][0], r[i][2]] for i in range(3)]
        s = [size[2], size[0], size[1]]
    parts.append(dict(g=group[0], n=name, s=[round(v, 3) for v in s], p=V(at), r=[round(v, 5) for row in r for v in row], c=color, m=material, **({"sh": shape} if shape else {}), **more))


def cyl(r, h, at, color, material="SmoothPlastic", rot=(0, 0, 0), name="Part", **more):
    part((2 * r, 2 * r, h), at, color, material, rot, name, "Cylinder", **more)


def ball(r, at, color, material="SmoothPlastic", name="Part", **more):
    part((2 * r, 2 * r, 2 * r), at, color, material, name=name, shape="Ball", **more)


def label(words, size, at, color, rot=(0, 0, 0), font="LuckiestGuy", back="#23262d", name="Sign", px=50, **more):
    part(size, at, back, "SmoothPlastic", rot, name, text=words, tc=color, font=font, px=px, **more)


def crates(items, s=2.5):
    for x, y, z, a in items:
        part((s, s, s), (x, y, z), "#a9784a", "WoodPlanks", (0, 0, a), "Crate")
        for k in (-1, 1):
            part((s + 0.14, s + 0.14, 0.3), (x, y, z + k * (s / 2 - 0.15)), "#7a4e2c", "Wood", (0, 0, a), "Rim")


def shop():
    wood, dark, light = "#a8713f", "#6f4629", "#c08a52"
    meta.update(cam=[(14.5, -30.5, 12.6), (0.9, -0.6, 5.9)], fov=36, clock=14.25, grass=[-600, -120, 600, 900], path=[[-160, -20, 160, 4]])
    G("Shop/Frame")
    for x in (-7.6, 7.6):
        for y in (-3.4, 3.4):
            part((0.7, 0.7, 8.6), (x, y, 4.4), dark, "Wood", name="Post")
    for i in range(6):
        part((15.8, 0.4, 1.36), (0, 3.4, 0.9 + i * 1.38), wood if i % 2 else "#9c6738", "WoodPlanks", name="Wall")
    part((15.9, 7.2, 0.4), (0, 0, 0.35), dark, "WoodPlanks", name="Floor")
    part((14.6, 1.3, 0.25), (0, 2.75, 5.1), dark, "Wood", name="Shelf")
    G("Shop")
    part((15.6, 2.7, 0.42), (0, -2.35, 3.85), light, "WoodPlanks", name="Counter")
    G("Shop/Front")
    for i in range(3):
        part((14.6, 0.34, 1.0), (0, -2.9, 1.05 + i * 1.02), wood if i % 2 else "#9c6738", "WoodPlanks", name="Board")
    G("Shop/Awning")
    for i in range(9):
        c, x = ("#d9482f" if i % 2 == 0 else "#f3efe6"), -8 + i * 2
        for side in (-1, 1):
            part((2.0, 5.2, 0.16), (x, -0.72 + side * 2.47, 9.55), c, "Fabric", (-20 * side, 0, 0), "Stripe")
        part((2.0, 0.12, 0.9), (x, -5.62, 8.2), c, "Fabric", name="Stripe"); cyl(1.0, 0.12, (x, -5.62, 7.76), c, "Fabric", (90, 0, 0), "Scallop")
    G("Shop/Sign")
    part((7.6, 0.45, 2.3), (0, -3.6, 12.1), dark, "Wood", name="Frame")
    label("SHOP", (7.0, 0.5, 1.8), (0, -3.66, 12.1), "#fff3dc", name="Board")
    for x in (-2.6, 2.6):
        part((0.35, 0.35, 1.6), (x, -3.4, 10.7), dark, "Wood", name="Leg")
    G("Shop/Goods")
    for x, y, c, h in ((-5.6, -2.5, "#3f8fe8", 1), (-4.35, -2.2, "#49b36b", 0.86), (-3.2, -2.6, "#9a5be0", 0.95)):
        ball(0.52 * h, (x, y, 4.06 + 0.5 * h), c, "Glass", "Potion", t=0.15); ball(0.4 * h, (x, y, 4.06 + 0.46 * h), c, "Neon", "Liquid"); cyl(0.17, 0.5, (x, y, 4.06 + 1.1 * h), "#e9e4da", "Glass", name="Neck"); cyl(0.2, 0.16, (x, y, 4.06 + 1.38 * h), "#8a5b34", "Wood", name="Cork")
    for x, z, a in ((5.6, 4.5, -6), (6.0, 5.45, 8)):
        part((1.9, 1.5, 0.92), (x, -2.2, z), "#c9a06a", "Cardboard", (0, 0, a), "Box")
    for i, c in enumerate(("#3f8fe8", "#e0b13a", "#49b36b", "#d9482f")):
        part((1.5, 0.35, 1.9), (-5.2 + i * 3.4, 3.05, 6.2), c, "SmoothPlastic", name="Book")
    G("Shop")
    part((2.2, 1.9, 1.9), (-0.6, -2.5, 5.01), "#ef8436", "WoodPlanks", name="Crate", price=99)
    G("Map/Props")
    crates(((11.4, -4.4, 1.35, 12), (13.9, -3.4, 1.35, -8), (12.4, -4.0, 3.85, 30)))
    cyl(1.35, 3.2, (-11.6, -3.6, 1.7), "#94623a", "WoodPlanks", name="Barrel"); [cyl(1.4, 0.24, (-11.6, -3.6, z), "#4b4d52", "Metal", name="Hoop") for z in (0.7, 2.7)]
    G("Map/Fence")
    for i in range(22):
        part((0.35, 0.35, 3), (-73 + i * 7, 8.6, 1.5), "#efe9de", "Wood", name="Post"); [part((7, 0.2, 0.42), (-69.5 + i * 7, 8.6, z), "#efe9de", "Wood", name="Rail") for z in (2.2, 1.2)]
    meta["bushes"] = [[-15.5, 5.4, 0, 1.0], [-18.6, 6, 0, 1.2], [15.8, 5.6, 0, 1.1], [18.8, 6.2, 0, 0.9], [-9.6, 5.6, 0, 0.9], [22, -17, 0, 1.1], [-22, -17, 0, 1]]
    trees.extend([[-24, 20, 0, 1.0], [-10, 27, 0, 1.1], [9, 24, 0, 1.0], [25, 17, 0, 1.1], [40, 34, 0, 1.2], [-42, 32, 0, 1.2], [18, 46, 0, 1.2], [-24, 52, 0, 1.2], [58, 60, 0, 1.3], [0, 70, 0, 1.3], [-60, 66, 0, 1.3]])


def lobby():
    wall, trim, dark = "#c9beb0", "#ece6da", "#2c2f38"
    meta.update(cam=[(13, -34, 9.4), (0.2, 0, 6.8)], fov=38, clock=20.4, night=True, grass=[-500, -120, 500, 500], path=[[-120, -48, 120, 2]], pine=True)
    G("Lobby/Entrance")
    part((34, 12, 0.7), (0, 8, 0.35), "#8d8678", "Concrete", name="Base"); part((15, 3, 0.7), (0, 0.8, 0.35), "#9d9586", "Concrete", name="Step"); part((17, 5, 0.35), (0, 0.4, 0.17), "#9d9586", "Concrete", name="Step")
    for x in (-6.2, 6.2):
        cyl(0.72, 10.4, (x, 3.4, 5.9), trim, "Marble", name="Column"); part((2, 2, 0.6), (x, 3.4, 1), trim, "Marble", name="Foot"); part((2, 2, 0.6), (x, 3.4, 11.1), trim, "Marble", name="Cap")
    part((15.4, 5.4, 0.9), (0, 3.4, 11.8), trim, "Concrete", name="Porch")
    label("LOBBY", (10.6, 0.5, 2.5), (0, 0.55, 13.6), "#ffe9c9", back="#20242e", name="Sign", glow=1)
    for x in (-3, 3):
        for z, h in ((9.7, 0.5), (0.95, 0.5), (4.6, 0.3)):
            part((5.7, 0.35, h), (x, 5.2, z), dark, "Metal", name="DoorFrame")
        for k in (-2.7, 2.7):
            part((0.4, 0.35, 9.2), (x + k, 5.2, 5.3), dark, "Metal", name="DoorFrame")
        part((5.2, 0.1, 8.6), (x, 5.2, 5.3), "#bcd3e6", "Glass", name="Door", t=0.82)
    G("Lobby/Building")
    for x in (-11.5, 11.5):
        part((11, 1.2, 13), (x, 5.6, 7.2), wall, "Brick", name="Wall"); part((1.2, 9, 13), (x * 1.44, 9.5, 7.2), wall, "Brick", name="Wall"); part((1.2, 8, 13), (x * 0.57, 10, 7.2), wall, "Brick", name="Wall")
    part((12, 1.2, 3.6), (0, 5.6, 11.9), wall, "Brick", name="Wall"); part((14.2, 0.6, 13), (0, 14, 7.2), "#d9b78a", "SmoothPlastic", name="BackWall")
    part((35.4, 10.4, 0.8), (0, 9.4, 14.1), trim, "Concrete", name="Roof"); part((33.4, 8.6, 1.1), (0, 9.4, 15), "#3b3f4a", "Concrete", name="Roof")
    part((11.8, 8, 0.2), (0, 9.8, 0.78), "#b98a5a", "WoodPlanks", name="Floor")
    for x in (-3.6, 0, 3.6):
        part((2.2, 0.3, 3.2), (x, 13.6, 6.8), dark, name="Frame"); part((1.8, 0.34, 2.8), (x, 13.56, 6.8), "#ef8436" if x == 0 else "#7d93b8", name="Poster")
    part((5, 1.6, 2.6), (0, 11.6, 2.0), "#7a4e2c", "WoodPlanks", name="Desk"); part((5.4, 2, 0.3), (0, 11.6, 3.4), trim, "Marble", name="DeskTop")
    G("Lobby/Windows")
    for x in (-13.2, -9.6, 9.6, 13.2):
        part((2.5, 0.3, 5.4), (x, 4.95, 6.7), dark, "Metal", name="Frame"); part((2.0, 0.34, 4.9), (x, 4.93, 6.7), "#ffcf92", "Neon", name="Glow"); part((2.0, 0.4, 0.2), (x, 4.9, 6.9), dark, "Metal", name="Bar"); part((0.2, 0.4, 4.9), (x, 4.9, 6.7), dark, "Metal", name="Bar")
        part((3, 0.9, 0.35), (x, 4.7, 3.8), trim, "Concrete", name="Sill")
    for x, n in ((-9.4, "LampLeft"), (9.4, "LampRight")):
        G("Lobby/" + n)
        cyl(0.75, 0.6, (x, -3.6, 0.5), "#2a2d36", "Metal", name="Foot"); cyl(0.24, 8.2, (x, -3.6, 4.6), "#2a2d36", "Metal", name="Pole")
        part((1.7, 1.7, 0.3), (x, -3.6, 8.7), "#2a2d36", "Metal", name="Base"); part((1.3, 1.3, 1.7), (x, -3.6, 9.7), "#ff8a26", "Neon", name="Light", light=[1.6, 34, "#ff9f52"])
        for a in (-0.7, 0.7):
            for b in (-0.7, 0.7):
                part((0.14, 0.14, 1.8), (x + a, -3.6 + b, 9.7), "#2a2d36", "Metal", name="Bar")
        part((2, 2, 0.35), (x, -3.6, 10.7), "#2a2d36", "Metal", name="Top"); part((1.0, 1.0, 0.35), (x, -3.6, 11.0), "#2a2d36", "Metal", name="Top")
    lights.extend([[0, 9, 9, 1.8, 22, "#ffd29a"], [0, 2, 10.6, 1.2, 18, "#ffd29a"]])
    G("Lobby/Plaza")
    for x in (-13.5, 13.5):
        part((6, 2, 1.7), (x, 1.3, 0.85), "#8d8678", "Concrete", name="Planter"); part((5.6, 1.7, 1.5), (x, 1.3, 2.1), "#3f7a3a", "LeafyGrass", name="Hedge")
    for x in (-14.5, 14.5):
        part((5, 1.5, 0.3), (x, -6.6, 1.6), "#8a5b34", "WoodPlanks", name="Bench"); [part((0.4, 1.3, 1.5), (x + k, -6.6, 0.8), dark, "Metal", name="Leg") for k in (-2, 2)]
    trees.extend([[-27, 13, 0, 1.0], [27, 12, 0, 1.0], [-38, 24, 0, 1.2], [40, 26, 0, 1.2], [-20, 32, 0, 1.2], [20, 34, 0, 1.2], [0, 40, 0, 1.2]])


def arena():
    st, li = "#c99f6e", "#e0bd8c"
    meta.update(cam=[(15, -34, 16), (0.6, 2.6, 3.0)], fov=41, clock=15.4, sand=[-600, -120, 600, 900], path=[])
    G("Arena/Floor")
    part((64, 48, 0.8), (0, 4, 0), "#c7a276", "Cobblestone", name="Floor"); part((26, 20, 0.12), (0, 3, 0.44), "#b48a5f", "Sandstone", name="Center")
    G("Arena/Wall")
    for i in range(7):
        x = -30 + i * 10
        part((3, 4.4, 13), (x, 27, 6.6), st, "Brick", name="Pillar"); part((3.8, 5, 0.8), (x, 27, 13.4), li, "Sandstone", name="Cap")
        if i < 6:
            part((7.2, 2.6, 4), (x + 5, 27.3, 11), st, "Brick", name="Arch"); part((7.2, 1.2, 9), (x + 5, 29, 4.9), "#8b6a48", "Brick", name="Back")
            for a in range(9):
                an = math.radians(a * 22.5); part((1.34, 2.9, 1.2), (x + 5 + 3.2 * math.cos(an), 27.2, 6.3 + 3.2 * math.sin(an)), li, "Sandstone", (0, -a * 22.5 + 90, 0), "Stone")
            if i % 2 == 0:
                part((3, 0.16, 5.6), (x + 5, 25.8, 10.2), "#b4442f", "Fabric", name="Banner"); part((1.4, 0.2, 1.4), (x + 5, 25.75, 10.9), "#f0d9a8", "Fabric", (0, 45, 0), "Mark")
    part((68, 4.6, 1.2), (0, 27.2, 14.4), li, "Sandstone", name="Walk")
    for i in range(23):
        part((1.6, 4.6, 1.6), (-33 + i * 3, 27.2, 15.7), st, "Brick", name="Merlon")
    for sx in (-1, 1):
        for i in range(4):
            y, h = 21 - i * 9, 9.5 - i * 2.1
            part((3.4, 3, h), (sx * 33, y, h / 2), st, "Brick", name="Pillar"); part((4, 3.6, 0.7), (sx * 33, y, h + 0.3), li, "Sandstone", name="Cap")
            if i < 3:
                part((1.6, 6, 4 - i * 0.6), (sx * 33, y - 4.5, 2 - i * 0.3), st, "Brick", name="Wall")
    G("Arena/Cover")
    for x, y, w, d, h in ((-3, 13, 9, 3, 4.2), (11, 11, 3.4, 3.4, 6.4), (-15, 12, 3.4, 3.4, 6.4)):
        part((w, d, h), (x, y, 0.4 + h / 2), st, "Brick", name="Block"); part((w + 0.5, d + 0.5, 0.5), (x, y, h + 0.6), li, "Sandstone", name="Cap")
    crates(((17, 4.5, 1.6, 10), (19.6, 5.4, 1.6, -14), (18.1, 5, 4.0, 24)), 2.4)
    G("Spawns")
    for i, (x, y) in enumerate(((-13, -4.5), (0.5, -1), (13.5, -6))):
        part((6.4, 6.4, 0.8), (x, y, 0.8), "#ef7d2d", "SmoothPlastic", name=f"Spawn{i + 1}", spawn=1)


def door():
    plaster, trim, dark = "#93a3bd", "#efeae0", "#6f4629"
    meta.update(cam=[(8.2, -26, 9.2), (0.2, 0, 6.7)], fov=38, clock=14.25, grass=[-400, 1.4, 400, 600], path=[[-2.6, 1.4, 2.6, 60]], room=True)
    G("Lobby/Floor")
    part((46, 31, 1), (0, -14.4, -0.5), "#8f6240", "WoodPlanks", (0, 0, 0), "Floor")
    part((7.4, 11, 0.12), (0, -7.2, 0.05), "#7c2f2a", "Carpet", name="Rug"); part((6.2, 9.8, 0.14), (0, -7.2, 0.06), "#b5584a", "Carpet", name="Rug"); part((5.4, 9.0, 0.16), (0, -7.2, 0.07), "#7c2f2a", "Carpet", name="Rug")
    W = 16.4
    G("Lobby/Walls")
    for sx in (-1, 1):
        part((17.6, 1.2, W), (sx * 11.2, 0.6, W / 2), plaster, "Plaster", name="Wall")
        part((17.4, 0.35, 3.4), (sx * 11.4, -0.12, 1.7), trim, "Wood", name="Panel"); part((17.4, 0.55, 0.35), (sx * 11.4, -0.2, 3.5), trim, "Wood", name="Trim"); part((17.4, 0.5, 0.6), (sx * 11.4, -0.2, 0.3), trim, "Wood", name="Trim")
        for i in range(4):
            part((3.4, 0.2, 2.0), (sx * (5 + i * 4.1), -0.27, 1.85), "#e2dcd0", "Wood", name="Panel")
        part((1, 32, W), (sx * 20.5, -15, W / 2), plaster, "Plaster", name="Wall")
    part((44, 1.0, 0.9), (0, -0.1, W - 0.4), trim, "Wood", name="Crown")
    G("Lobby/Furniture")
    x, c = -10.6, "#3d6d8f"
    part((7.4, 2.6, 1.1), (x, -2.3, 1.2), c, "Fabric", name="Seat"); part((7.4, 0.9, 2.7), (x, -1.2, 2.5), c, "Fabric", name="Back"); [part((0.95, 2.9, 2.1), (x + k, -2.3, 1.5), c, "Fabric", name="Arm") for k in (-3.8, 3.8)]
    part((1.9, 0.6, 1.5), (x - 2, -2.0, 2.4), "#e9b04c", "Fabric", (18, 0, 8), "Pillow"); part((1.9, 0.6, 1.5), (x + 2.2, -2.0, 2.4), "#e9b04c", "Fabric", (18, 0, -10), "Pillow")
    cyl(1.1, 1.9, (7.4, -2.1, 0.95), "#d9d3c6", "Concrete", name="Pot")
    for i in range(7):
        ball(rnd.uniform(0.7, 1.05), (7.4 + math.cos(i) * 0.75, -2.1 + math.sin(i) * 0.6, 2.7 + i * 0.36), "#4c8a3b", "LeafyGrass", "Leaves")
    part((6.4, 0.3, 4.6), (12.6, -0.15, 8.4), dark, "Wood", name="Frame"); label("RULES\nBe kind\nNo spam\nHave fun", (5.7, 0.34, 3.9), (12.6, -0.18, 8.4), "#ffe9c9", back="#20242e", name="Board", font="FredokaOne", px=40)
    part((5, 0.3, 3.6), (-10.8, -0.15, 8.6), "#d8b45c", "Metal", name="Frame"); part((4.4, 0.34, 3.0), (-10.8, -0.17, 8.6), "#7fb2dd", name="Painting"); part((4.4, 0.36, 1.0), (-10.8, -0.18, 7.6), "#4c8a3b", name="Painting")
    lights.extend([[-6, -14, 14, 0.9, 50, "#fff1e0"], [8, -18, 14, 0.7, 50, "#fff1e0"]])
    trees.extend([[-9, 34, 0, 0.9], [7, 48, 0, 1.0], [-18, 54, 0, 1.2], [18, 40, 0, 1.0], [-2, 80, 0, 1.2]])


def obby():
    rock = "#8f8a86"
    meta.update(cam=[(15, -44, 11), (23.2, 0, 1.6)], fov=40, clock=14.2, pine=True, canyon=True, path=[])
    def pillar(name, x, w, z, grass=True):
        G("Obby/" + name if False else "Obby")
        part((w, 5.4, 1.0), (x, 0, z - 0.5), "#6fa04a" if grass else "#d5cfc4", "Grass" if grass else "Marble", name=name)
        G("Obby/Pillars")
        part((w - 0.5, 4.9, 3.2), (x, 0, z - 2.5), rock, "Cobblestone", name="Pillar"); part((w - 1.3, 4.0, 60), (x, 0, z - 33.5), rock, "Cobblestone", name="Pillar")
    pillar("Jump1", 12, 5, 0.6); pillar("Jump2", 22.5, 5, 1.2)
    G("Obby"); part((5, 5.2, 0.9), (36.4, 0, 1.25), "#ef8436", "WoodPlanks", name="Jump3")
    pillar("Finish", 46.5, 9, 2.2, False); pillar("Ground", 0, 8, 0)
    G("Obby"); part((5, 4, 0.3), (0, 0, 0.1), "#3fbf86", "SmoothPlastic", name="Start", spawn=1)
    G("Obby/Flag")
    for y in (-2.1, 2.1):
        cyl(0.24, 8.2, (48.2, y, 6.2), "#e9e4da", name="Pole"); ball(0.34, (48.2, y, 10.4), "#e8c46a", "Metal", "Knob")
    for i in range(6):
        for k in range(2):
            part((0.14, 0.7, 0.7), (48.2, -1.75 + i * 0.7, 9.6 - k * 0.7), "#1d1f25" if (i + k) % 2 else "#f4f1ea", "Fabric", name="Check")
    meta["islands"] = [[-16, 62, 20, -1], [6, 88, 26, 7], [30, 72, 17, -4], [58, 90, 28, 10], [84, 66, 20, 1], [34, 150, 44, 16], [-40, 120, 36, 13], [110, 140, 46, 20], [-6, 34, 8, -9], [62, 36, 9, -8]]
    for x, y, w, z in meta["islands"]:
        for i in range(max(1, int(w / 7))):
            trees.append([round(x + rnd.uniform(-w, w) * 0.3, 1), round(y + rnd.uniform(-w, w) * 0.24, 1), z, round(rnd.uniform(0.7, 1.0), 2)])


out = sys.argv[1]
for scene in (shop, lobby, arena, door, obby):
    for l in (parts, trees, lights, texts):
        l.clear()
    meta.clear(); rnd.seed(7); scene()
    data = json.dumps(dict(parts=parts, trees=trees, lights=lights, **meta), separators=(",", ":"))
    xml = f'<roblox version="4"><Item class="Configuration" referent="A"><Properties><string name="Name">{scene.__name__}</string></Properties>'
    for i in range(0, len(data), 150000):
        xml += f'<Item class="StringValue" referent="S{i}"><Properties><string name="Name">{i // 150000}</string><string name="Value"><![CDATA[{data[i:i + 150000]}]]></string></Properties></Item>'
    open(os.path.join(out, scene.__name__ + ".rbxmx"), "w", encoding="utf8").write(xml + "</Item></roblox>")
    print(scene.__name__, len(parts), "parts", len(data) // 1024, "KB")
here = os.path.dirname(os.path.abspath(__file__))
source = open(os.path.join(here, "Build.luau"), encoding="utf8").read()
open(os.path.join(out, "Build.rbxmx"), "w", encoding="utf8").write(f'<roblox version="4"><Item class="ModuleScript" referent="B"><Properties><string name="Name">Build</string><ProtectedString name="Source"><![CDATA[{source}]]></ProtectedString></Properties></Item></roblox>')
