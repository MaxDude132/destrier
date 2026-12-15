# Float arithmetic: a 600 x 400 Mandelbrot set, up to 200 steps per point.
def escape(cr, ci):
    zr = zi = 0.0
    steps = 0
    while steps < 200 and zr * zr + zi * zi <= 4.0:
        zr, zi = zr * zr - zi * zi + cr, 2.0 * zr * zi + ci
        steps += 1
    return steps


total = 0
for y in range(400):
    ci = y / 200.0 - 1.0
    for x in range(600):
        total += escape(x / 200.0 - 2.0, ci)
print(total)
