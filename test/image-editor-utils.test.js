const test = require("node:test");
const assert = require("node:assert/strict");
const utils = require("../dist/image-editor-utils.js");

function pixels(width, height, background, content) {
  const data = new Uint8ClampedArray(width * height * 4);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const color = content && content(x, y) ? content(x, y) : background;
      const index = (y * width + x) * 4;
      data.set(color, index);
    }
  }
  return data;
}

test("normalizeCropRect rounds and clamps a dragged rectangle", () => {
  assert.deepEqual(utils.normalizeCropRect(100, 80, 9.6, 10.4, 95, 75), {
    x: 10, y: 10, width: 90, height: 70
  });
});

test("normalizeCropRect rejects an area smaller than ten pixels", () => {
  assert.equal(utils.normalizeCropRect(100, 80, 0, 0, 9, 30), null);
  assert.equal(utils.normalizeCropRect(100, 80, 0, 0, 30, 9), null);
});

test("normalizeCropRect rejects missing canvas dimensions", () => {
  assert.equal(utils.normalizeCropRect(0, 80, 0, 0, 30, 30), null);
});

test("centerCropRect centers an even-sized crop", () => {
  assert.deepEqual(utils.centerCropRect(1200, 1600, 800, 1000), {
    x: 200, y: 300, width: 800, height: 1000
  });
});

test("centerCropRect clamps requested dimensions to the canvas", () => {
  assert.deepEqual(utils.centerCropRect(400, 300, 800, 700), {
    x: 0, y: 0, width: 400, height: 300
  });
});

test("ratioCropRect crops a tall canvas to four by five", () => {
  assert.deepEqual(utils.ratioCropRect(1200, 1600, 0.8), {
    x: 0, y: 50, width: 1200, height: 1500
  });
});

test("ratioCropRect crops a wide canvas to square", () => {
  assert.deepEqual(utils.ratioCropRect(1600, 900, 1), {
    x: 350, y: 0, width: 900, height: 900
  });
});

test("ratioCropRect rejects zero and invalid ratios", () => {
  assert.equal(utils.ratioCropRect(100, 100, 0), null);
  assert.equal(utils.ratioCropRect(100, 100, "wrong"), null);
});

test("fitWidthSize preserves aspect ratio at the detail width", () => {
  assert.deepEqual(utils.fitWidthSize(1200, 1600, 860), { width: 860, height: 1147 });
});

test("fitWidthSize never enlarges a narrow image", () => {
  assert.equal(utils.fitWidthSize(800, 1200, 860), null);
});

test("findTrimRect removes solid white margins with explicit padding", () => {
  const data = pixels(10, 10, [255, 255, 255, 255], (x, y) =>
    x >= 2 && x <= 7 && y >= 3 && y <= 8 ? [200, 0, 0, 255] : null
  );
  assert.deepEqual(utils.findTrimRect(data, 10, 10, { padding: 1 }), {
    x: 1, y: 2, width: 8, height: 8
  });
});

test("findTrimRect supports transparent margins", () => {
  const data = pixels(8, 8, [0, 0, 0, 0], (x, y) =>
    x >= 2 && x <= 5 && y >= 1 && y <= 6 ? [0, 120, 220, 255] : null
  );
  assert.deepEqual(utils.findTrimRect(data, 8, 8, { padding: 0 }), {
    x: 2, y: 1, width: 4, height: 6
  });
});

test("findTrimRect returns null for a uniform image", () => {
  assert.equal(utils.findTrimRect(pixels(6, 6, [255, 255, 255, 255]), 6, 6), null);
});

test("findTrimRect refuses to trim when content occupies almost all pixels", () => {
  const data = pixels(20, 20, [255, 255, 255, 255], (x, y) =>
    x > 0 && x < 19 && y > 0 && y < 19 ? [0, 0, 0, 255] : null
  );
  assert.equal(utils.findTrimRect(data, 20, 20, { padding: 1 }), null);
});

test("findTrimRect rejects malformed pixel buffers", () => {
  assert.equal(utils.findTrimRect(new Uint8ClampedArray(3), 5, 5), null);
});

test("replaceAt replaces only the selected detail image without mutating input", () => {
  const original = ["first.jpg", "second.jpg", "third.jpg"];
  const next = utils.replaceAt(original, 1, "edited.png");
  assert.deepEqual(next, ["first.jpg", "edited.png", "third.jpg"]);
  assert.deepEqual(original, ["first.jpg", "second.jpg", "third.jpg"]);
});

test("replaceAt rejects stale detail image positions", () => {
  assert.equal(utils.replaceAt(["first.jpg"], -1, "edited.png"), null);
  assert.equal(utils.replaceAt(["first.jpg"], 1, "edited.png"), null);
});

test("replaceUrl replaces every occurrence of only the original URL", () => {
  const oldUrl = "https://old.example/a.jpg";
  const html = `<p>앞</p><img src="${oldUrl}"><img src="https://keep.example/b.jpg"><a href="${oldUrl}">원본</a>`;
  assert.equal(
    utils.replaceUrl(html, oldUrl, "https://new.example/edited.png"),
    '<p>앞</p><img src="https://new.example/edited.png"><img src="https://keep.example/b.jpg"><a href="https://new.example/edited.png">원본</a>'
  );
});

test("replaceUrl preserves HTML when the original URL is empty or absent", () => {
  const html = '<img src="https://keep.example/a.jpg">';
  assert.equal(utils.replaceUrl(html, "", "new"), html);
  assert.equal(utils.replaceUrl(html, "missing", "new"), html);
});
