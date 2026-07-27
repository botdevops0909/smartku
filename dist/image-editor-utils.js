(function (root, factory) {
  var api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  root.ImageEditorUtils = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  function finitePositive(value) {
    var number = Number(value);
    return Number.isFinite(number) && number > 0 ? number : 0;
  }

  function normalizeCropRect(canvasWidth, canvasHeight, x, y, width, height, minimum) {
    canvasWidth = Math.round(finitePositive(canvasWidth));
    canvasHeight = Math.round(finitePositive(canvasHeight));
    minimum = Math.max(1, Math.round(finitePositive(minimum) || 10));
    x = Math.max(0, Math.round(Number(x) || 0));
    y = Math.max(0, Math.round(Number(y) || 0));
    width = Math.min(canvasWidth - x, Math.round(Number(width) || 0));
    height = Math.min(canvasHeight - y, Math.round(Number(height) || 0));
    if (!canvasWidth || !canvasHeight || width < minimum || height < minimum) return null;
    return { x: x, y: y, width: width, height: height };
  }

  function centerCropRect(canvasWidth, canvasHeight, width, height, minimum) {
    canvasWidth = Math.round(finitePositive(canvasWidth));
    canvasHeight = Math.round(finitePositive(canvasHeight));
    width = Math.min(canvasWidth, Math.round(finitePositive(width)));
    height = Math.min(canvasHeight, Math.round(finitePositive(height)));
    return normalizeCropRect(
      canvasWidth, canvasHeight,
      (canvasWidth - width) / 2, (canvasHeight - height) / 2,
      width, height, minimum
    );
  }

  function ratioCropRect(canvasWidth, canvasHeight, ratio, minimum) {
    canvasWidth = Math.round(finitePositive(canvasWidth));
    canvasHeight = Math.round(finitePositive(canvasHeight));
    ratio = finitePositive(ratio);
    if (!canvasWidth || !canvasHeight || !ratio) return null;
    var width = canvasWidth;
    var height = canvasHeight;
    if (width / height > ratio) width = Math.round(height * ratio);
    else height = Math.round(width / ratio);
    return centerCropRect(canvasWidth, canvasHeight, width, height, minimum);
  }

  function fitWidthSize(width, height, maximumWidth) {
    width = Math.round(finitePositive(width));
    height = Math.round(finitePositive(height));
    maximumWidth = Math.round(finitePositive(maximumWidth));
    if (!width || !height || !maximumWidth || width <= maximumWidth) return null;
    return { width: maximumWidth, height: Math.max(1, Math.round(height * maximumWidth / width)) };
  }

  function findTrimRect(pixels, width, height, options) {
    width = Math.round(finitePositive(width));
    height = Math.round(finitePositive(height));
    if (!pixels || pixels.length !== width * height * 4 || !width || !height) return null;
    options = options || {};
    var threshold = finitePositive(options.threshold) || 34;
    var corners = [[0, 0], [width - 1, 0], [0, height - 1], [width - 1, height - 1]];
    var background = [0, 0, 0, 0];
    corners.forEach(function (point) {
      var index = (point[1] * width + point[0]) * 4;
      for (var channel = 0; channel < 4; channel++) background[channel] += pixels[index + channel] / corners.length;
    });
    function isContent(x, y) {
      var index = (y * width + x) * 4;
      if (pixels[index + 3] < 12 && background[3] < 12) return false;
      return Math.abs(pixels[index] - background[0]) +
        Math.abs(pixels[index + 1] - background[1]) +
        Math.abs(pixels[index + 2] - background[2]) +
        Math.abs(pixels[index + 3] - background[3]) > threshold;
    }
    var left = width, top = height, right = -1, bottom = -1;
    for (var y = 0; y < height; y++) {
      for (var x = 0; x < width; x++) {
        if (!isContent(x, y)) continue;
        if (x < left) left = x;
        if (x > right) right = x;
        if (y < top) top = y;
        if (y > bottom) bottom = y;
      }
    }
    if (right < left || bottom < top) return null;
    var padding = options.padding == null
      ? Math.max(2, Math.round(Math.min(width, height) * 0.01))
      : Math.max(0, Math.round(Number(options.padding) || 0));
    left = Math.max(0, left - padding);
    top = Math.max(0, top - padding);
    right = Math.min(width - 1, right + padding);
    bottom = Math.min(height - 1, bottom + padding);
    var rect = { x: left, y: top, width: right - left + 1, height: bottom - top + 1 };
    var maximumAreaRatio = finitePositive(options.maximumAreaRatio) || 0.98;
    return rect.width * rect.height > width * height * maximumAreaRatio ? null : rect;
  }

  function replaceAt(values, index, replacement) {
    if (!Array.isArray(values) || !Number.isInteger(index) || index < 0 || index >= values.length) return null;
    var next = values.slice();
    next[index] = replacement;
    return next;
  }

  function replaceUrl(html, originalUrl, replacementUrl) {
    html = String(html || "");
    originalUrl = String(originalUrl || "");
    if (!originalUrl) return html;
    return html.split(originalUrl).join(String(replacementUrl || ""));
  }

  return {
    normalizeCropRect: normalizeCropRect,
    centerCropRect: centerCropRect,
    ratioCropRect: ratioCropRect,
    fitWidthSize: fitWidthSize,
    findTrimRect: findTrimRect,
    replaceAt: replaceAt,
    replaceUrl: replaceUrl
  };
});
