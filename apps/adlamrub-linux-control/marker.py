"""Identify only frames containing the marker painted by the current fixture."""

START = (255, 0, 255)
END = (0, 255, 255)
COLORS = ((255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 0))


def stripe(challenge):
    return [START, *(COLORS[(challenge >> shift) & 3] for shift in range(30, -1, -2)), END]


def matches_frame(data, width, height, stride, offset, challenge):
    if not (72 <= width <= 1920 and 12 <= height <= 1080 and stride >= 4 * width
            and offset >= 0 and len(data) >= offset + stride * (height - 1) + 4 * width):
        return False
    expected = stripe(challenge)

    def near(pixel, color):
        red, green, blue = color
        return (abs(data[pixel] - blue) <= 35 and abs(data[pixel + 1] - green) <= 35
                and abs(data[pixel + 2] - red) <= 35)

    for y in range(1, height, 4):
        row = offset + y * stride
        for x in range(0, width - 72, 2):
            if not near(row + 4 * x, START):
                continue
            start = x
            while start and near(row + 4 * (start - 1), START):
                start -= 1
            end = x + 1
            while end < width and end - start <= 48 and near(row + 4 * end, START):
                end += 1
            size = end - start
            if not 4 <= size <= 48 or x > start + 1:
                continue
            for candidate in range(max(end, start + 17 * size - 20), min(width, start + 17 * size + 21)):
                if not near(row + 4 * candidate, END):
                    continue
                step = (candidate - start) / 17
                if step >= 4 and all(
                    near(row + 4 * int(start + (i + 0.5) * step), color)
                    for i, color in enumerate(expected[:-1])
                ):
                    return True
    return False
