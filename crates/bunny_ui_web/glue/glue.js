// The glue: the browser side of the hand-written FFI border.
// It forwards DOM events into the wasm exports and paints the RGBA
// frames the engine hands back. No frameworks, no bindgen output —
// this file IS the web platform layer.

// `host` and `surface` come from surface.js, loaded before this file.
// The 2d context is claimed on the FIRST blit, never at load: a canvas
// that has answered "2d" can never answer "webgl2".
let paintCanvas = null;
let paintContext = null;
function painter() {
  if (!paintContext) {
    paintCanvas = surface("2d");
    paintContext = paintCanvas.getContext("2d");
  }
  return paintContext;
}

// The wire contract this file mirrors (bunny_ui::dom::ABI_VERSION):
// the key table, the modifier bits, the import/export surface. The
// wasm exports its own number; boot compares the two and refuses a
// pairing this mirror was not written for.
const EXPECTED_ABI = 28;

// Which wasm this page boots: the page sets `window.BUNNY_WASM`
// before this script loads (`bunny run` and `bunny build` write it).
// There is no default — a page that names none says so.
const WASM_URL = window.BUNNY_WASM;
const RUST_MAIN = window.BUNNY_RUST_MAIN === true;
// The entry export, the same door the element glue has.
const START_EXPORT = window.BUNNY_START || "start";

let wasm = null;
let frameArmed = false;
let wakeArmed = false;
let lastTick = 0;
let lastBox = [0, 0, 1];

// The hidden ink canvas: the engine's TextEngine measures and rasters
// through it. Grow-only, read often (getImageData every raster).
const decoder = new TextDecoder();
let inkCanvas = null;
let inkContext = null;

function inkSurface(width, height) {
  if (!inkCanvas) {
    inkCanvas = document.createElement("canvas");
    inkCanvas.width = 256;
    inkCanvas.height = 64;
    inkContext = inkCanvas.getContext("2d", { willReadFrequently: true });
  }
  if (inkCanvas.width < width) inkCanvas.width = width;
  if (inkCanvas.height < height) inkCanvas.height = height;
  return inkContext;
}

// The family name off the border, or null for the face nobody named —
// a zero length is the common case and costs one comparison.
function familyOf(pointer, length) {
  return length
    ? decoder.decode(new Uint8Array(wasm.memory.buffer, pointer, length))
    : null;
}

// A family the app NAMED comes first and the house stack stays behind
// it as the fallback — a name this machine does not carry then reads
// in the face it would have had anyway.
function cssFont(size, weight, mono, italic, named) {
  const house = mono
    ? 'ui-monospace, Menlo, Consolas, monospace'
    : 'system-ui, -apple-system, "Segoe UI", sans-serif';
  const family = named ? `"${named.replace(/"/g, "")}", ${house}` : house;
  // CSS order is style, then weight, then size — a leaning label is a
  // real face, never a skew we paint ourselves
  return `${italic ? "italic " : ""}${weight} ${size}px ${family}`;
}

// Sets one line's face on the ink and answers the scale it is set at and
// the line's width in CSS px. The page shapes its text at the device's
// size and takes a variable face's optical size from the CSS one; a canvas
// sets one size for both. A face that draws the same at either size is
// set at the device's, where the page shapes it. One whose cut follows the
// size (an optical-size axis: Inter set at twice its size is its display
// cut, 7% narrower than the page's) is set at the page's own size, and a
// raster scales it to the device's.
function setLine(ink, text, size, weight, mono, italic, family, tracking, ratio) {
  // kerning as the page's own text has it: a canvas left at "auto"
  // measures a line with spaces wider than the element that shows it,
  // and breaks a paragraph a word early
  ink.fontKerning = "normal";
  // `.tracking`: the letters spread as the page spreads them
  ink.font = cssFont(size, weight, mono, italic, family);
  ink.letterSpacing = `${tracking}px`;
  const page = ink.measureText(text).width;
  ink.font = cssFont(size * ratio, weight, mono, italic, family);
  ink.letterSpacing = `${tracking * ratio}px`;
  const device = ink.measureText(text).width / ratio;
  if (Math.abs(page - device) <= Math.max(page, device) * 1e-4) {
    return { set: ratio, width: device };
  }
  ink.font = cssFont(size, weight, mono, italic, family);
  ink.letterSpacing = `${tracking}px`;
  return { set: 1, width: page };
}

// The engine names a key by what it types with NO modifier — so a
// chord on shifted punctuation is spellable at all. `event.key` has the
// shift APPLIED (shift and backslash arrives as a pipe), so the chord
// road asks the keyboard layout instead.
//
// getLayoutMap reads the USER'S OWN layout, which is the only correct
// answer: a table of US pairs would be wrong on a Brazilian keyboard.
// Where the browser has no such map the base falls back to the typed
// character — today's behaviour, and never a crash.
let layoutMap = null;
if (navigator.keyboard && navigator.keyboard.getLayoutMap) {
  navigator.keyboard.getLayoutMap().then((map) => {
    layoutMap = map;
  });
}

function baseChar(event) {
  const base = layoutMap && event.code ? layoutMap.get(event.code) : undefined;
  return base && base.length === 1 ? base : event.key;
}

function requestFrame() {
  if (frameArmed) return;
  frameArmed = true;
  requestAnimationFrame((timestamp) => {
    frameArmed = false;
    const dt = lastTick ? (timestamp - lastTick) / 1000 : 1 / 60;
    lastTick = timestamp;
    wasm.bunny_frame(dt);
  });
}

// Decoded images by split key ("hi:lo"). A missing entry = still
// decoding; null = the browser could not read the bytes (permanent —
// the engine never re-registers, nothing loops).
const images = new Map();
// SVG bytes: the markup's first tag, past a byte order mark, white space,
// an XML declaration and comments
function isSvg(bytes) {
  const head = new TextDecoder().decode(bytes.subarray(0, 1024)).replace(/^\uFEFF/, "");
  return /^\s*(<\?xml[^>]*>\s*)?(<!--[\s\S]*?-->\s*)*(<!DOCTYPE[^>]*>\s*)?<svg[\s>]/i.test(head);
}

function imageKey(hi, lo) {
  // wasm hands u32 arguments through the SIGNED i32 border while the
  // patch decoder reads unsigned — normalize or the same key differs
  return `${hi >>> 0}:${lo >>> 0}`;
}

// The host overlay: the page's own elements over the canvas — one
// `<video>` per video host, placed by the engine's boxes each present
// (`docs/video.md`). The overlay is a child of the host that outlives
// the surface: `surface()` keeps it across a tier swap by its mark, and
// `js_host_begin` puts it back should anything else have taken it.
// Pointer events pass through it to the canvas. Each host gets a clip
// div on the window the layout granted, holding the element at the
// whole box — the mac's container and tenant, in CSS — so a feed half
// scrolled off is cut, never rescaled.
//
// The z-order law: the element is ABOVE the canvas, whatever the scene
// paints after the host is under it. The desktops lift that tail onto
// a segment surface; this page does not yet, and says so in the doc.
let overlay = null;
// path → { clip, video, stamp, stream }: the mounted elements, by the
// host's identity
const hosted = new Map();
// what the pass in flight placed; the rest is swept at `js_host_end`
let touched = null;

function hostOverlay() {
  if (!overlay) {
    overlay = document.createElement("div");
    overlay.dataset.bunnyKeep = "";
    overlay.style.cssText = "position:absolute;inset:0;overflow:hidden;pointer-events:none;";
  }
  if (overlay.parentNode !== host) {
    // the host anchors its children's absolute boxes
    if (getComputedStyle(host).position === "static") host.style.position = "relative";
    host.appendChild(overlay);
  }
  return overlay;
}

// The stream behind a handle — the registry the page filled (media.js,
// loaded before this file). A page without one, or a zero, plays
// nothing: the element stays black.
function mediaOf(stream) {
  return typeof bunnyMedia === "object" && stream ? bunnyMedia.get(stream) : null;
}

// glue_gl.js may be absent (a build without the tier, a file that
// failed to load). Every verb answers zero, `gl_init` included, so the
// tier refuses and the page presents by CPU.
function bunnyGlStubsOrNothing() {
  const stubs = {};
  for (const name of GPU_VERBS) stubs[name] = () => 0;
  return stubs;
}

const GPU_VERBS = [
  "gl_init", "gl_log", "gl_island_blit", "gl_page_blit", "gl_now", "gl_teardown", "gl_resize",
  "gl_viewport", "gl_scissor", "gl_clear_color", "gl_clear", "gl_enable", "gl_disable",
  "gl_blend_func_separate", "gl_pixel_storei", "gl_finish", "gl_flush",
  "gl_compile_shader", "gl_link_program", "gl_bind_attrib_location", "gl_use_program",
  "gl_uniform_location", "gl_uniform_block", "gl_uniform1i", "gl_uniform4f", "gl_last_log",
  "gl_create_buffer", "gl_bind_buffer", "gl_bind_buffer_base", "gl_buffer_data_size",
  "gl_buffer_sub_data", "gl_delete_buffer",
  "gl_create_vertex_array", "gl_bind_vertex_array", "gl_enable_vertex_attrib_array",
  "gl_vertex_attrib_pointer", "gl_vertex_attrib_divisor",
  "gl_create_texture", "gl_bind_texture", "gl_active_texture", "gl_tex_parameteri",
  "gl_tex_image_2d", "gl_tex_sub_image_2d", "gl_delete_texture",
  "gl_create_framebuffer", "gl_bind_framebuffer", "gl_framebuffer_texture_2d",
  "gl_check_framebuffer_status", "gl_delete_framebuffer",
  "gl_draw_arrays", "gl_draw_arrays_instanced", "gl_read_pixels",
  "gl_uniform4fv", "gl_buffer_data", "gl_delete_vertex_array", "gl_vertex_attrib_i_pointer",
  "gl_framebuffer_renderbuffer", "gl_create_renderbuffer", "gl_delete_renderbuffer",
  "gl_renderbuffer_storage_multisample", "gl_blit_framebuffer", "gl_invalidate_framebuffer",
  "gl_draw_buffers", "gl_read_buffer", "gl_clear_bufferfv",
  "gl_has_timers", "gl_timer_begin", "gl_timer_end", "gl_timer_read",
  "gl_depth_func", "gl_depth_mask", "gl_cull_face", "gl_front_face", "gl_clear_depth",
  "gl_draw_elements_instanced",
];

// The import modules are named as RELATIVE specifiers (`./bunny.js`,
// `./bunny_gpu.js`): this file instantiates the wasm itself and the
// names are just keys here, but a page whose loader is someone else's
// (wasm-bindgen's) resolves them as ES modules beside the generated JS —
// `glue/esm/` is that road, and the two must agree on the names.
const imports = {
  "./bunny_gpu.js":
    typeof bunnyGlImports === "object" ? bunnyGlImports : bunnyGlStubsOrNothing(),
  "./bunny.js": {
    // The focused box copied: the text goes to the platform's clipboard.
    // Called inside the stroke's own keydown, which is the user gesture
    // the browser wants; a refusal (no permission, no focus) is silent.
    js_clipboard_write(pointer, length) {
      const text = decoder.decode(new Uint8Array(wasm.memory.buffer, pointer, length));
      if (navigator.clipboard) navigator.clipboard.writeText(text).catch(() => {});
    },
    // The cursor the scene wants under the pointer — the shell's table:
    // 0 arrow, 1 text, 2 pointing, 3 cell, 4 resize left-right, 5 up-down.
    js_set_cursor(kind) {
      host.style.cursor = CURSORS[kind >>> 0] || "default";
    },
    // the page's clock, for the engine's stage timers
    js_now() {
      return performance.now();
    },
    js_viewport_width() {
      return lastBox[0];
    },
    js_viewport_height() {
      return lastBox[1];
    },
    js_viewport_scale() {
      return lastBox[2];
    },
    js_blit(pointer, width, height) {
      const context = painter();
      if (paintCanvas.width !== width || paintCanvas.height !== height) {
        paintCanvas.width = width;
        paintCanvas.height = height;
      }
      const pixels = new Uint8ClampedArray(
        wasm.memory.buffer,
        pointer,
        width * height * 4,
      );
      context.putImageData(new ImageData(pixels, width, height), 0, 0);
    },
    js_request_frame() {
      requestFrame();
    },
    // A task woke: ONE turn, out of the current job. The flag folds a
    // burst of sends into a single wake, and the microtask keeps the
    // engine off the stack of whatever called back.
    js_request_wake() {
      if (wakeArmed) return;
      wakeArmed = true;
      queueMicrotask(() => {
        wakeArmed = false;
        wasm.bunny_wake();
        followText();
      });
    },
    // dom-mode imports — the single binary carries both shells, and
    // this page only ever drives the canvas one
    js_apply_patches() {},
    js_island_rect() {},
    // A panic on its way out of wasm: decode the message and log it, so
    // an abort is a sentence instead of `unreachable` and a stack of
    // numbers.
    js_panic(pointer, length) {
      const bytes = new Uint8Array(wasm.memory.buffer, pointer, length);
      console.error("bunny panic: " + new TextDecoder().decode(bytes));
    },
    // A host pass opens: nothing is placed yet.
    js_host_begin() {
      hostOverlay();
      touched = new Set();
    },
    // One video host by its path: the box (x, y, w, h) and the window
    // the clip lets through (vx, vy, vw, vh), box-local — CSS px both.
    // The clip div lands on the window and the element keeps the whole
    // box inside it, so the cut shows through and the picture never
    // rescales; an empty window hides, never unmounts. A stamp gates the
    // attribute writes, and the stream is rewired only when the HANDLE
    // changed — writing the same one again restarts the playback.
    js_host_video(pointer, length, stream, x, y, w, h, vx, vy, vw, vh, flags, radius) {
      const path = decoder.decode(new Uint8Array(wasm.memory.buffer, pointer, length));
      let slot = hosted.get(path);
      if (!slot) {
        const clip = document.createElement("div");
        clip.style.cssText = "position:absolute;overflow:hidden;";
        // muted, inline and autoplaying: the audio is the app's business,
        // on an element of its own or none
        const video = document.createElement("video");
        video.autoplay = true;
        video.muted = true;
        video.playsInline = true;
        video.setAttribute("playsinline", "");
        video.style.cssText = "position:absolute;display:block;pointer-events:none;";
        clip.appendChild(video);
        hostOverlay().appendChild(clip);
        slot = { clip, video, stamp: "", stream: 0 };
        hosted.set(path, slot);
      }
      if (touched) touched.add(path);
      const { clip, video } = slot;
      if (vw <= 0 || vh <= 0) {
        clip.style.display = "none";
      } else {
        clip.style.display = "";
        clip.style.left = `${x + vx}px`;
        clip.style.top = `${y + vy}px`;
        clip.style.width = `${vw}px`;
        clip.style.height = `${vh}px`;
        video.style.left = `${-vx}px`;
        video.style.top = `${-vy}px`;
        video.style.width = `${w}px`;
        video.style.height = `${h}px`;
      }
      const handle = stream >>> 0;
      const stamp = `${handle}|${flags >>> 0}|${radius}`;
      if (slot.stamp === stamp) return;
      slot.stamp = stamp;
      video.style.objectFit = flags & 2 ? "cover" : "contain";
      // the selfie: flipped in place, around the element's own centre
      video.style.transform = flags & 1 ? "scaleX(-1)" : "";
      // the corners are the BOX's, so they ride the element: a feed half
      // scrolled off keeps its rounded corners where they are and the
      // clip's cut edge stays straight, as a clipped rounded box paints
      video.style.borderRadius = radius > 0 ? `${radius}px` : "";
      if (slot.stream !== handle) {
        slot.stream = handle;
        video.srcObject = mediaOf(handle);
        video.play().catch(() => {});
      }
    },
    // The pass closes: whatever it did not place left the scene, and
    // its element goes with it. The stream stays the page's to stop.
    js_host_end() {
      if (!touched) return;
      for (const [path, slot] of hosted) {
        if (touched.has(path)) continue;
        slot.video.srcObject = null;
        slot.clip.remove();
        hosted.delete(path);
      }
      touched = null;
    },
    // The image edge: the engine hands the encoded bytes ONCE; the
    // browser decodes off-thread and calls bunny_image_ready when the
    // bitmap lands. Broken bytes park a null and never call back.
    js_image_register(hi, lo, pointer, length) {
      const key = imageKey(hi, lo);
      const bytes = new Uint8Array(wasm.memory.buffer, pointer, length).slice();
      if (isSvg(bytes)) {
        // a bitmap cannot be decoded from SVG bytes: the picture loads as
        // an image and stays a vector, drawn at whatever size is asked
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/svg+xml" }));
        const picture = new Image();
        picture.onload = () => {
          URL.revokeObjectURL(url);
          images.set(key, picture);
          wasm.bunny_image_ready(hi, lo);
        };
        picture.onerror = () => {
          URL.revokeObjectURL(url);
          images.set(key, null);
        };
        picture.src = url;
        return;
      }
      createImageBitmap(new Blob([bytes]))
        .then((bitmap) => {
          images.set(key, bitmap);
          wasm.bunny_image_ready(hi, lo);
        })
        .catch(() => {
          images.set(key, null);
        });
    },
    // Writes [width, height] as two u32 at `out`; [0, 0] = not decoded.
    js_image_size(hi, lo, out) {
      const bitmap = images.get(imageKey(hi, lo));
      const view = new Uint32Array(wasm.memory.buffer, out, 2);
      view[0] = bitmap ? bitmap.naturalWidth ?? bitmap.width : 0;
      view[1] = bitmap ? bitmap.naturalHeight ?? bitmap.height : 0;
    },
    // Draws the bitmap at exactly width×height physical px and writes
    // the straight-alpha RGBA back (getImageData is straight by spec).
    js_image_raster(hi, lo, width, height, out) {
      const bitmap = images.get(imageKey(hi, lo));
      if (!bitmap) return;
      const ink = inkSurface(width, height);
      ink.setTransform(1, 0, 0, 1, 0, 0);
      ink.clearRect(0, 0, width, height);
      ink.imageSmoothingEnabled = true;
      // the filter the page's own <img> is drawn with — bilinear, the
      // browser's "low": "high" resamples an enlarged picture with a
      // cubic, and every pixel of it lands one step from the page's
      ink.imageSmoothingQuality = "low";
      ink.drawImage(bitmap, 0, 0, width, height);
      const pixels = ink.getImageData(0, 0, width, height).data;
      new Uint8Array(wasm.memory.buffer, out, width * height * 4).set(pixels);
    },
    // Writes [width, ascent, descent] as three f64 at `out` — logical
    // px. Ascent/descent come from the FONT's bounding box (stable per
    // font); an empty string keeps the metrics and reports width 0.
    js_measure_text(
      pointer,
      length,
      size,
      weight,
      mono,
      italic,
      familyPointer,
      familyLength,
      out,
      tracking = 0,
    ) {
      const text = decoder.decode(
        new Uint8Array(wasm.memory.buffer, pointer, length),
      );
      const ratio = globalThis.devicePixelRatio || 1;
      const family = familyOf(familyPointer, familyLength);
      const ink = inkSurface(1, 1);
      const line = text ? setLine(ink, text, size, weight, mono, italic, family, tracking, ratio) : null;
      // the ascent and descent at the device's size, as the page lays
      // text out on a HiDPI screen: they round there
      ink.font = cssFont(size * ratio, weight, mono, italic, family);
      const probe = ink.measureText(text || "Mg");
      const metrics = new Float64Array(wasm.memory.buffer, out, 3);
      metrics[0] = line ? line.width : 0;
      metrics[1] = (probe.fontBoundingBoxAscent ?? size * ratio * 0.8) / ratio;
      metrics[2] = (probe.fontBoundingBoxDescent ?? size * ratio * 0.25) / ratio;
    },
    // Draws one line into a width×height physical rectangle and copies
    // the RGBA into wasm memory at `out`. getImageData hands back
    // straight alpha — the compositor's contract, no conversion here.
    js_raster_text(
      pointer,
      length,
      size,
      weight,
      mono,
      italic,
      familyPointer,
      familyLength,
      scale,
      width,
      height,
      descent,
      color,
      out,
      tracking = 0,
    ) {
      const text = decoder.decode(
        new Uint8Array(wasm.memory.buffer, pointer, length),
      );
      const ink = inkSurface(width, height);
      ink.setTransform(1, 0, 0, 1, 0, 0);
      ink.clearRect(0, 0, width, height);
      const line = setLine(ink, text, size, weight, mono, italic, familyOf(familyPointer, familyLength), tracking, scale);
      // a face set at the page's size is scaled to the device's
      ink.setTransform(scale / line.set, 0, 0, scale / line.set, 0, 0);
      ink.textBaseline = "alphabetic";
      const r = (color >>> 24) & 0xff;
      const g = (color >>> 16) & 0xff;
      const b = (color >>> 8) & 0xff;
      const a = color & 0xff;
      ink.fillStyle = `rgba(${r}, ${g}, ${b}, ${a / 255})`;
      // baseline sits `descent` above the box bottom — the ceil slack
      // stays on top, mirroring the desktop engine
      ink.fillText(text, 0, (height - descent * scale) / (scale / line.set));
      const pixels = ink.getImageData(0, 0, width, height).data;
      new Uint8Array(wasm.memory.buffer, out, width * height * 4).set(pixels);
    },
  },
};

// The page's own import modules, merged in before the boot: an app
// whose wasm imports from a module of its own (`app`, say) hands the
// functions over as `window.BUNNY_IMPORTS = { app: { … } }`, and they
// reach the instance back through `window.__bunny`.
Object.assign(imports, window.BUNNY_IMPORTS || {});

const CURSORS = [
  "default", "text", "pointer", "cell", "col-resize", "row-resize",
  "ew-resize", "ns-resize", "nwse-resize", "nesw-resize",
  "grab", "grabbing", "move", "crosshair",
];

function sendText(text) {
  const bytes = new TextEncoder().encode(text);
  const pointer = wasm.bunny_alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, pointer, bytes.length).set(bytes);
  wasm.bunny_text(pointer, bytes.length);
}
// The languages the reader prefers, best first, as the browser lists
// them — one comma-joined list, the shell's report to the runtime
const readerLanguages = () =>
  (navigator.languages && navigator.languages.length ? navigator.languages : [navigator.language || "en"]).join(",");
function sendLanguages(list) {
  const bytes = new TextEncoder().encode(list);
  const pointer = wasm.bunny_alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, pointer, bytes.length).set(bytes);
  wasm.bunny_set_languages(pointer, bytes.length);
}

// The engine's key table, mirrored (bunny_ui_web::named_key).
const KEYS = {
  Backspace: 1,
  Delete: 2,
  ArrowLeft: 3,
  ArrowRight: 4,
  Home: 5,
  End: 6,
  Escape: 7,
  ArrowUp: 8,
  ArrowDown: 9,
  Enter: 10,
  Tab: 11,
  PageUp: 12,
  PageDown: 13,
  Insert: 14,
};

// The keys a field asks a software keyboard for, as the editable's
// `inputmode` — `bunny_caret_keyboard` answers an index into this table
// (bunny_ui_web::keyboard_code).
const INPUT_MODES = ["text", "email", "numeric", "decimal", "tel", "url", "search"];

// A trackpad's pinch, said by the browser as a turn of the wheel with
// control held: Chromium makes the turn −100·ln(ratio) pixels, so the
// ratio of the span comes back out of it. A mouse's notch is a line or a
// page, made pixels first, and no single turn is taken for more than
// doubling or halving.
const pinchRatio = (event) => {
  const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 400 : 1;
  return Math.min(2, Math.max(0.5, Math.exp((-event.deltaY * unit) / 100)));
};

// The function row: `F1` to `F24`, sent as 101 to 124.
const FUNCTION_KEY = /^F([1-9]|1[0-9]|2[0-4])$/;

// The keys whose going down or coming up is itself the news.
const MODIFIER_KEYS = new Set(["Shift", "Meta", "Control", "Alt"]);

// Set when the page attaches: moves the composition editable to wherever
// the engine's keyboard is taking text (see the composition road).
let followText = () => {};

// 1 shift, 2 command, 4 option, 8 control — the engine's bits.
function modifiers(event) {
  return (
    (event.shiftKey ? 1 : 0) |
    (event.metaKey ? 2 : 0) |
    (event.altKey ? 4 : 0) |
    (event.ctrlKey ? 8 : 0)
  );
}

// No wasm named, no boot: the page says what is missing instead of
// fetching a file that is not there.
function missingWasm() {
  const notice = document.createElement("pre");
  notice.textContent = "This page names no wasm: set window.BUNNY_WASM before the glue loads.";
  host.replaceChildren(notice);
  return new Error(notice.textContent);
}
const booting = WASM_URL
  ? WebAssembly.instantiateStreaming(fetch(WASM_URL), imports)
  : Promise.reject(missingWasm());
booting.then(
  ({ instance }) => {
    wasm = instance.exports;
    window.__bunny = wasm;
    if (typeof gpuAttach === "function") gpuAttach(wasm);
    // probe builds: the hit table of the last layout, for a runner
    // that clicks what a page without elements cannot select
    if (wasm.bunny_hits_json && wasm.bunny_probe_ptr) {
      window.__bunnyHits = () => {
        const len = wasm.bunny_hits_json() >>> 0;
        const ptr = wasm.bunny_probe_ptr() >>> 0;
        return JSON.parse(new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, ptr, len)));
      };
    }
    // the ABI gate: a missing export counts as version 0
    const abi = wasm.bunny_abi_version ? wasm.bunny_abi_version() >>> 0 : 0;
    if (abi !== EXPECTED_ABI) {
      wasm = null;
      const notice = document.createElement("pre");
      notice.textContent =
        `This page speaks ABI ${EXPECTED_ABI}. ` +
        `The wasm speaks ABI ${abi}. ` +
        `Deploy the page and the wasm together, then reload.`;
      host.replaceChildren(notice);
      return;
    }
    // `?present=gpu`: the GPU tier takes the page whatever its own probe of
    // the device says (and `?present=cpu` keeps it off the page)
    if (new URLSearchParams(location.search).get("present") === "gpu" && wasm.bunny_gpu_forced) {
      wasm.bunny_gpu_forced();
    }
    const scale = window.devicePixelRatio || 1;
    const rect = host.getBoundingClientRect();
    lastBox = [rect.width, rect.height, scale];
    // the languages go in BEFORE the start: the first frame is already
    // the reader's, and no frame is rebuilt for the report
    if (wasm.bunny_set_languages) sendLanguages(readerLanguages());
    // Rust exports its C-ABI main shim from a binary, with argc and argv.
    // The app's mount reads the viewport through the imports above.
    if (RUST_MAIN) {
      wasm.main(0, 0);
    } else {
      wasm[START_EXPORT](rect.width, rect.height, scale);
    }

    // The box follows the page — the host's own size, and the screen's
    // ratio — so a phone that turns lays the scene out again.
    const resize = () => {
      const box = host.getBoundingClientRect();
      const ratio = window.devicePixelRatio || 1;
      if (box.width === lastBox[0] && box.height === lastBox[1] && ratio === lastBox[2]) return;
      lastBox = [box.width, box.height, ratio];
      wasm.bunny_resize(box.width, box.height, ratio);
    };
    new ResizeObserver(resize).observe(host);
    // the ratio changes when a window crosses screens: a query pinned to
    // the CURRENT ratio fires once when it stops matching, and is re-armed
    const watchScale = () => {
      matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`).addEventListener(
        "change",
        () => {
          resize();
          watchScale();
        },
        { once: true },
      );
    };
    watchScale();

    // Is motion welcome? The PLATFORM answers. This shell drives every
    // animation itself, so the preference silences springs and clocks
    // alike — and a reader who changes their mind is heard at once.
    if (wasm.bunny_set_motion) {
      const query = matchMedia("(prefers-reduced-motion: reduce)");
      wasm.bunny_set_motion(query.matches ? 0 : 1);
      query.addEventListener("change", (event) => {
        if (wasm) wasm.bunny_set_motion(event.matches ? 0 : 1);
      });
    }
    // a reader who changes their languages is heard at once
    if (wasm.bunny_set_languages) {
      addEventListener("languagechange", () => {
        if (wasm) sendLanguages(readerLanguages());
      });
    }

    // A finger on the host is the scene's whole: no pan or zoom of the
    // browser's, no callout, no selection, no tap flash — a drag reaches
    // the recognizer instead of moving the page.
    host.style.touchAction = "none";
    host.style.userSelect = "none";
    host.style.setProperty("-webkit-user-select", "none");
    host.style.setProperty("-webkit-touch-callout", "none");
    host.style.setProperty("-webkit-tap-highlight-color", "transparent");

    const point = (event) => {
      const rect = host.getBoundingClientRect();
      return [event.clientX - rect.left, event.clientY - rect.top];
    };
    // the tooltip's slow clock: two beats after the pointer settles —
    // the first ages the wait, the second shows. The engine no-ops the
    // strays, so the glue never has to know whether one is pending.
    let tooltipBeats = [];
    const armTooltip = () => {
      tooltipBeats.forEach(clearTimeout);
      tooltipBeats = [
        setTimeout(() => wasm.bunny_tooltip_tick(), 360),
        setTimeout(() => wasm.bunny_tooltip_tick(), 720),
      ];
    };
    // The finger's road. Down the pointer's, a finger was a mouse that
    // drags — a drag over a list swept a selection and the list never
    // moved. The engine's recognizer, the one the phone shells feed,
    // decides what a touch meant instead: a tap, a pan that slides the
    // content and flings on after the lift, a hold that opens a menu. A
    // wasm without the door keeps the pointer's road for every pointer.
    const fingers = new Set();
    // where the mouse last stood — a trackpad's pinch zooms around it
    let lastPoint = [0, 0];
    // Safari's pinch in flight: the `scale` its last gesture event said, 0
    // when none is
    let pinchScale = 0;
    let fingerLifted = -Infinity;
    // did the last press come from a finger? its keyboard is a phone's
    let byFinger = false;
    const touch = (event, phase) => {
      if (event.pointerType !== "touch" || !wasm.bunny_touch) return false;
      if (phase === 0) fingers.add(event.pointerId);
      if (phase > 1) {
        fingers.delete(event.pointerId);
        fingerLifted = event.timeStamp;
      }
      const [x, y] = point(event);
      wasm.bunny_touch(phase, event.pointerId >>> 0, x, y, event.timeStamp, event.isPrimary ? 1 : 0);
      return true;
    };
    host.addEventListener("pointermove", (event) => {
      if (touch(event, 1)) return;
      const [x, y] = point(event);
      lastPoint = [x, y];
      wasm.bunny_pointer_move(x, y, modifiers(event));
      armTooltip();
    });
    host.addEventListener("pointerdown", (event) => {
      byFinger = event.pointerType === "touch";
      // a finger's keyboard comes with its tap's click (see below)
      if (touch(event, 0)) return;
      const [x, y] = point(event);
      // the middle press is the scene's: no autoscroll over a canvas
      if (event.button === 1) event.preventDefault();
      // `pointerdown` reports detail 0 — the browser only counts on
      // `mousedown`, and this door stays on pointer events so touch
      // and pen keep working. The shell counts, from the event's own
      // timestamp and the button it came from.
      // the same four bits a stroke carries: what the hand holds means
      // the same thing whether it arrives with a key or with a click
      wasm.bunny_pointer_down(x, y, event.timeStamp, event.button, modifiers(event));
      followText();
    });
    host.addEventListener("contextmenu", (event) => {
      // the scene offers its own menu — the browser's stays home
      event.preventDefault();
      // and a finger's hold IS the recognizer's menu: the browser's word
      // for the same hold would open it a second time
      const fromFinger =
        fingers.size > 0 || event.pointerType === "touch" || event.timeStamp - fingerLifted < 800;
      if (wasm.bunny_touch && fromFinger) return;
      const [x, y] = point(event);
      wasm.bunny_context_click(x, y, modifiers(event));
    });
    host.addEventListener("pointerup", (event) => {
      if (touch(event, 2)) return;
      const [x, y] = point(event);
      // the middle and the secondary lift end a drag a box may hold
      if ((event.button === 1 || event.button === 2) && wasm.bunny_button_up) {
        wasm.bunny_button_up(x, y, event.button);
        return;
      }
      wasm.bunny_pointer_up(x, y);
      followText();
    });
    // the browser took the finger (a gesture of the system's): a press in
    // flight fires nothing
    host.addEventListener("pointercancel", (event) => touch(event, 3));
    // The keyboard a finger raises comes with its tap's `click`. A phone
    // opens the keys only for a focus taken inside a gesture it trusts, and
    // the click it makes of a tap is the one every phone trusts: an iPhone
    // grants nothing to a `touchend`, which it may dispatch outside the tap.
    // A press the recognizer decided at the lift (a field in a scroll
    // region) has put the keyboard on its field by then too.
    host.addEventListener("click", () => {
      if (byFinger || fingerFirst()) summon();
    });
    // Before its click the tap hands the browser a compatibility `mousedown`,
    // whose default focused the host and took the focus from the editable —
    // the keys rose and fell at once. While the keyboard is taking text, the
    // default goes; a press of the mouse keeps the editable's focus the same
    // way.
    host.addEventListener("mousedown", (event) => {
      if (document.activeElement === ime || takesText()) event.preventDefault();
    });
    host.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        const [x, y] = point(event);
        // A trackpad's pinch comes as a turn with control held: a box that
        // zooms takes it as the pinch it is, and a turn nobody zoomed goes on
        // as the wheel it always was. Inside Safari's own pinch (below) the
        // turn is that gesture's, never a second zoom.
        if (event.ctrlKey && wasm.bunny_magnify) {
          if (pinchScale) return;
          if (wasm.bunny_magnify(x, y, pinchRatio(event))) return;
        }
        wasm.bunny_wheel(x, y, event.deltaX, event.deltaY, modifiers(event));
        // the same two beats end the scroll gesture: the region that
        // took the wheel keeps it until they land
        armTooltip();
      },
      { passive: false },
    );
    // Safari says a trackpad's pinch with gesture events of its own, the
    // `scale` counted from the gesture's start, and zooms the page unless the
    // default goes. A phone's two fingers make them too: those are the
    // fingers' (`bunny_touch`), so a gesture that begins with a finger down is
    // left alone.
    host.addEventListener("gesturestart", (event) => {
      if (fingers.size > 0 || !wasm.bunny_magnify) return;
      event.preventDefault();
      pinchScale = 1;
    });
    host.addEventListener("gesturechange", (event) => {
      if (!pinchScale) return;
      event.preventDefault();
      const scale = event.scale > 0 ? event.scale : pinchScale;
      const ratio = scale / pinchScale;
      pinchScale = scale;
      const [x, y] = Number.isFinite(event.clientX) ? point(event) : lastPoint;
      if (ratio !== 1) wasm.bunny_magnify(x, y, ratio);
    });
    host.addEventListener("gestureend", (event) => {
      if (!pinchScale) return;
      event.preventDefault();
      pinchScale = 0;
    });
    // The composition road. Canvas mode owns no editable element, so an input
    // method had nothing to compose into: Latin typing, dead keys and AltGr
    // arrive by `keydown`, and a composition — every CJK reader's — produced
    // nothing at all. A hidden editable is the input method's target while the
    // engine's keyboard takes text: it stands under the caret, so the
    // candidates open there, and hands the composition over as marked text and
    // its commit as text. It lives on the BODY, never in the host, whose
    // children are the drawing surface and are replaced whole.
    const ime = document.createElement("textarea");
    ime.setAttribute("aria-hidden", "true");
    ime.setAttribute("autocomplete", "off");
    ime.setAttribute("autocorrect", "off");
    ime.setAttribute("autocapitalize", "off");
    ime.spellcheck = false;
    ime.tabIndex = -1;
    // Sixteen pixels: iOS zooms the page into an editable whose text is
    // smaller, and a page zoomed by a focus stays zoomed. The ink is
    // transparent too — iOS draws its caret over an invisible element.
    ime.style.cssText =
      "position:fixed;left:0;top:0;width:1px;height:16px;padding:0;margin:0;border:0;" +
      "font-size:16px;color:transparent;caret-color:transparent;background:transparent;" +
      "opacity:0;resize:none;overflow:hidden;pointer-events:none;white-space:pre;z-index:-1";
    document.body.appendChild(ime);
    let composing = false;
    // Did a tap focus the editable, so a keyboard rose with it? A focus
    // taken any other way raised none.
    let granted = false;
    // the blur in flight is ours, never the reader's
    let releasing = false;
    const release = () => {
      releasing = true;
      ime.blur();
      releasing = false;
    };
    // Is the engine's keyboard taking text? (The caret it would type at is
    // then in `bunny_caret_x`, `_y` and `_height`.)
    const takesText = () => !!(wasm && wasm.bunny_text_caret && wasm.bunny_text_caret());
    // Does a finger drive this device? Its keys rise only for a tap.
    const fingerFirst = () => matchMedia("(pointer: coarse)").matches;
    // The editable stands under the caret, so an input method's candidates
    // open there. A finger's keyboard is a phone's, whose candidates ride the
    // keys, and the browser scrolls the whole page to reveal an editable the
    // keys would cover — the engine already lifts the field above them, so
    // the page moved twice. There the editable stands at the top.
    const place = () => {
      // the keys the field asks for: a phone lays out an `@` for an address
      // and a pad for a code, and lays them out again when the keyboard
      // moves to a field of another kind while it is up
      const mode = INPUT_MODES[wasm.bunny_caret_keyboard ? wasm.bunny_caret_keyboard() : 0] || "text";
      if (ime.inputMode !== mode) ime.inputMode = mode;
      const box = host.getBoundingClientRect();
      ime.style.left = `${box.left + wasm.bunny_caret_x()}px`;
      const top = byFinger ? Math.max(0, box.top) : box.top + wasm.bunny_caret_y();
      ime.style.top = `${top}px`;
      ime.style.height = `${Math.max(1, wasm.bunny_caret_height())}px`;
    };
    // The editable follows the keyboard: focused, under the caret, exactly
    // while the engine takes text — asked after anything that could move it.
    // Not on a device a finger drives: a focus no tap asked for raises no
    // keys there, and it strands the next tap's — an iPhone raises nothing
    // for a focus that lands where the focus already is. There the editable
    // waits for the finger's tap (`summon`).
    followText = () => {
      if (!takesText()) {
        if (document.activeElement === ime && !composing) release();
        return;
      }
      place();
      if (document.activeElement !== ime && !fingerFirst()) {
        ime.focus({ preventScroll: true });
        granted = false;
      }
    };
    // The tap's own focus — the one place a phone raises the keys.
    const summon = () => {
      if (!takesText()) {
        if (document.activeElement === ime && !composing) release();
        return;
      }
      place();
      if (document.activeElement !== ime) ime.focus({ preventScroll: true });
      granted = true;
    };
    // The reader put the keys away while a field held them: iOS's Done
    // blurs the editable, and Android's back key hides the keys and leaves
    // it focused. Either way the field lets the keyboard go, as on the
    // phones — kept, it would raise the keys again at the next tap
    // anywhere. Only a keyboard a finger raised is put away: a page that
    // lost the focus whole (another tab, another window) and a desktop's
    // editable keep the field as it was.
    const dismiss = () => {
      if (wasm.bunny_keyboard_dismissed && wasm.bunny_text_caret()) wasm.bunny_keyboard_dismissed();
    };
    ime.addEventListener("blur", () => {
      const raised = granted;
      granted = false;
      measureKeys();
      if (raised && !releasing && !composing && document.hasFocus()) dismiss();
    });
    ime.addEventListener("focus", () => {
      restHeight = host.getBoundingClientRect().height;
      measureKeys();
    });
    // The keys' overlap. The browser shrinks its VISUAL viewport under the
    // keys and leaves the page its size, so the overlap is what the visual
    // viewport lost above the host's bottom (or the page's, where the host
    // runs past it) — told to the engine, whose root lays itself out above
    // the keys. Only while the editable holds the focus, and unzoomed: a
    // pinch shrinks the visual viewport too, and is no keyboard.
    const keys = window.visualViewport;
    // less than this is a toolbar settling, not a keyboard
    const KEYS_MIN = 80;
    let overlap = 0;
    // A browser that resizes the PAGE under the keys instead (Firefox, an
    // older Chrome) shrinks the host itself, and the scene follows it with
    // no overlap to tell; the keys are there when the host lost their height
    // since the editable took the focus.
    let restHeight = 0;
    let keysUp = false;
    function measureKeys() {
      if (!keys || !wasm.bunny_keyboard) return;
      const typing = document.activeElement === ime && Math.abs(keys.scale - 1) < 0.01;
      const box = host.getBoundingClientRect();
      // the layout viewport's own bottom: some browsers shrink `innerHeight`
      // with the keys, never the initial containing block
      const page = Math.max(window.innerHeight, document.documentElement.clientHeight);
      const bottom = Math.min(box.bottom, page);
      const now = typing ? Math.max(0, Math.round(bottom - (keys.offsetTop + keys.height))) : 0;
      const up = typing && (now >= KEYS_MIN || restHeight - box.height >= KEYS_MIN);
      // the keys went down under a focused editable: Android's back key
      const fell = keysUp && !up && typing && granted;
      keysUp = up;
      if (now !== overlap) {
        overlap = now;
        wasm.bunny_keyboard(now);
      }
      if (fell) {
        release();
        dismiss();
      }
    }
    if (keys) {
      keys.addEventListener("resize", measureKeys);
      keys.addEventListener("scroll", measureKeys);
    }
    const sendMarked = (value) => {
      if (!wasm.bunny_marked) return;
      const encoded = new TextEncoder().encode(value);
      const pointer = wasm.bunny_alloc(encoded.length);
      new Uint8Array(wasm.memory.buffer, pointer >>> 0, encoded.length).set(encoded);
      wasm.bunny_marked(pointer, encoded.length);
    };
    ime.addEventListener("compositionstart", () => {
      composing = true;
    });
    ime.addEventListener("compositionupdate", (event) => sendMarked(event.data || ""));
    ime.addEventListener("compositionend", (event) => {
      composing = false;
      // the commit replaces what is marked; an empty one cancels the mark
      if (event.data) sendText(event.data);
      else sendMarked("");
      ime.value = "";
      followText();
    });
    // what arrives by `input` and never by `keydown`: a driver's insertText, a
    // keyboard that types without keys. A composition's own input events are
    // the composition's, and it already spoke for them
    ime.addEventListener("input", (event) => {
      if (composing || event.isComposing) return;
      if (event.inputType === "insertText" && event.data) sendText(event.data);
      ime.value = "";
    });

    // a modifier's release types nothing and makes no stroke: the
    // state it leaves is the whole event
    window.addEventListener("keyup", (event) => {
      if (MODIFIER_KEYS.has(event.key) && wasm && wasm.bunny_modifiers) {
        wasm.bunny_modifiers(modifiers(event));
      }
    });
    window.addEventListener("keydown", (event) => {
      // a key the input method is composing with is the input method's:
      // it commits, walks the candidates, cancels — none of it is ours
      if (event.isComposing || event.keyCode === 229) return;
      const mods = modifiers(event);
      if (MODIFIER_KEYS.has(event.key)) {
        if (wasm.bunny_modifiers) wasm.bunny_modifiers(mods);
        return;
      }
      // the function row is the browser's as much as the page's — F5
      // reloads, F12 opens the tools — so its default goes only when
      // the app took the key
      const row = FUNCTION_KEY.exec(event.key);
      if (row) {
        if (wasm.bunny_key(100 + Number(row[1]), mods)) event.preventDefault();
        return;
      }
      const code = KEYS[event.key];
      if (code !== undefined) {
        event.preventDefault();
        wasm.bunny_key(code, mods);
        return;
      }
      if (event.key.length !== 1) return;
      // the paste chord keeps its default: the `paste` event below IS the
      // clipboard read, and a prevented keydown never fires it
      const paste = (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "v";
      if (!paste) event.preventDefault();
      // a command stroke is a stroke; a bare character is TEXT, so
      // typing takes the same road a paste and a composition take
      if (event.metaKey || event.ctrlKey) {
        wasm.bunny_key_char(baseChar(event).codePointAt(0), mods);
      } else {
        sendText(event.key);
      }
    });
    // after every key — a Tab, an Escape, a binding may have moved the keyboard
    window.addEventListener("keydown", () => followText());
    // The paste road: a page cannot read the clipboard on a keystroke,
    // so cmd-v is let through above and the browser's own `paste` event
    // carries the text — through the same door typing takes.
    window.addEventListener("paste", (event) => {
      const text = event.clipboardData ? event.clipboardData.getData("text/plain") : "";
      event.preventDefault();
      if (text) sendText(text);
    });
  },
);
