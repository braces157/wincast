(function heroField() {
  const hero = document.querySelector(".hero");
  const canvas = document.querySelector(".field");
  if (!hero || !canvas) return;
  const ctx = canvas.getContext("2d", { alpha: true });
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  const SIZE = 52;
  const GAP = 16;
  const PITCH = SIZE + GAP;
  const RADIUS = 270;
  const RADIUS_SQ = RADIUS * RADIUS;
  const GLOW_R = Math.round(RADIUS * 1.35);

  let W = 0, H = 0, dpr = 1;
  let cols = 0, rows = 0, ox = 0;
  let tiles = [];
  let activeSet = new Set();
  let baseCanvas = null;
  let glowCanvas = null;
  let sprites = [];
  let spritesReady = false;
  let heroRect = { left: 0, top: 0 };

  const light = { x: 0, y: 0, tx: 0, ty: 0 };
  let lastPointer = -1e9;
  const ripples = [];
  let running = false;
  let visible = true;
  let lastDrawTime = 0;

  function drawRoundedRect(c, x, y, s, r) {
    c.beginPath();
    c.moveTo(x + r, y);
    c.arcTo(x + s, y, x + s, y + s, r);
    c.arcTo(x + s, y + s, x, y + s, r);
    c.arcTo(x, y + s, x, y, r);
    c.arcTo(x, y, x + s, y, r);
    c.closePath();
  }

  // Pre-render the radial spotlight glow once offscreen
  function buildGlow() {
    const dim = GLOW_R * 2;
    glowCanvas = document.createElement("canvas");
    glowCanvas.width = dim;
    glowCanvas.height = dim;
    const gctx = glowCanvas.getContext("2d");
    const grad = gctx.createRadialGradient(GLOW_R, GLOW_R, 0, GLOW_R, GLOW_R, GLOW_R);
    grad.addColorStop(0, "rgba(96,205,255,0.13)");
    grad.addColorStop(0.55, "rgba(96,205,255,0.04)");
    grad.addColorStop(1, "rgba(96,205,255,0)");
    gctx.fillStyle = grad;
    gctx.fillRect(0, 0, dim, dim);
  }

  // Pre-rasterize all real SVG icons into offscreen tile bitmaps once (zero Path2D stroking per frame)
  function buildSprites(scale) {
    const iconsApi = window.WCIcons;
    if (!iconsApi || !iconsApi.FIELD_KEYS) return;
    const keys = iconsApi.FIELD_KEYS;
    const px = Math.ceil(SIZE * scale);
    const pad = Math.round(SIZE * 0.24 * scale);
    const iconPx = px - pad * 2;
    const nextSprites = new Array(keys.length);
    let loaded = 0;

    keys.forEach((key, idx) => {
      const svgStr = iconsApi.standaloneSvg(key, "#D4D8E4");
      const blobUrl = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svgStr);
      const img = new Image();
      img.decoding = "async";
      img.onload = () => {
        const tile = document.createElement("canvas");
        tile.width = px;
        tile.height = px;
        const tc = tile.getContext("2d");
        tc.save();
        tc.scale(scale, scale);
        drawRoundedRect(tc, 0.5, 0.5, SIZE - 1, 13);
        tc.fillStyle = "rgba(26, 27, 34, 0.92)";
        tc.fill();
        tc.strokeStyle = "rgba(255, 255, 255, 0.16)";
        tc.lineWidth = 1;
        tc.stroke();
        tc.restore();
        tc.drawImage(img, pad, pad, iconPx, iconPx);
        nextSprites[idx] = tile;
        loaded++;
        if (loaded === keys.length) {
          sprites = nextSprites;
          spritesReady = true;
        }
      };
      img.src = blobUrl;
    });
  }

  function refreshHeroRect() {
    const r = hero.getBoundingClientRect();
    heroRect.left = r.left;
    heroRect.top = r.top;
  }

  function build() {
    const rect = hero.getBoundingClientRect();
    heroRect.left = rect.left;
    heroRect.top = rect.top;
    W = Math.ceil(rect.width);
    H = Math.ceil(Math.min(rect.height, 1320));
    dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    canvas.width = Math.ceil(W * dpr);
    canvas.height = Math.ceil(H * dpr);
    canvas.style.height = H + "px";

    cols = Math.ceil(W / PITCH) + 1;
    rows = Math.ceil(H / PITCH) + 1;
    ox = (W - (cols * PITCH - GAP)) / 2;

    const iconCount = window.WCIcons?.FIELD_KEYS?.length || 1;
    tiles = [];
    activeSet.clear();
    let seed = 13;
    const rand = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
    const half = SIZE / 2;
    for (let r = 0; r < rows; r++) {
      for (let c = 0; c < cols; c++) {
        const x = ox + c * PITCH;
        const y = 18 + r * PITCH;
        tiles.push({
          x,
          y,
          cx: x + half,
          cy: y + half,
          g: Math.floor(rand() * iconCount),
          v: 0,
        });
      }
    }

    // Pre-bake base grid + vertical vignette fade (avoids expensive CSS mask-image compositing)
    baseCanvas = document.createElement("canvas");
    baseCanvas.width = canvas.width;
    baseCanvas.height = canvas.height;
    const b = baseCanvas.getContext("2d");
    b.scale(dpr, dpr);
    b.fillStyle = "rgba(255,255,255,0.015)";
    b.strokeStyle = "rgba(255,255,255,0.042)";
    b.lineWidth = 1;
    for (let i = 0; i < tiles.length; i++) {
      const t = tiles[i];
      drawRoundedRect(b, t.x, t.y, SIZE, 13);
      b.fill();
      b.stroke();
    }
    b.globalCompositeOperation = "destination-in";
    const maskGrad = b.createLinearGradient(0, 0, 0, H);
    maskGrad.addColorStop(0, "rgba(0,0,0,0)");
    maskGrad.addColorStop(Math.min(130 / H, 0.2), "rgba(0,0,0,1)");
    maskGrad.addColorStop(0.55, "rgba(0,0,0,1)");
    maskGrad.addColorStop(0.94, "rgba(0,0,0,0)");
    b.fillStyle = maskGrad;
    b.fillRect(0, 0, W, H);
    b.globalCompositeOperation = "source-over";

    if (!glowCanvas) buildGlow();
    buildSprites(dpr);

    if (!light.x) {
      light.x = light.tx = W * 0.5;
      light.y = light.ty = H * 0.26;
    }
  }

  function ripple(x, y, strength = 1) {
    ripples.push({ x, y, t0: performance.now(), s: strength });
    start();
  }

  function addCandidatesInBox(minX, maxX, minY, maxY, out) {
    const c0 = Math.max(0, Math.floor((minX - ox) / PITCH));
    const c1 = Math.min(cols - 1, Math.ceil((maxX - ox) / PITCH));
    const r0 = Math.max(0, Math.floor((minY - 18) / PITCH));
    const r1 = Math.min(rows - 1, Math.ceil((maxY - 18) / PITCH));
    for (let r = r0; r <= r1; r++) {
      const rowOffset = r * cols;
      for (let c = c0; c <= c1; c++) {
        out.add(rowOffset + c);
      }
    }
  }

  function frame(now) {
    if (!running) return;
    if (document.hidden || !visible) {
      running = false;
      return;
    }

    const pointerIdle = now - lastPointer > 2600;
    const hasRipples = ripples.length > 0;
    // Cap idle ambient orbit to ~30fps; run full 60fps during pointer movement or ripples
    if (pointerIdle && !hasRipples && now - lastDrawTime < 32) {
      requestAnimationFrame(frame);
      return;
    }
    lastDrawTime = now;

    if (pointerIdle) {
      light.tx = W * 0.5 + Math.sin(now * 0.00038) * W * 0.34;
      light.ty = H * 0.24 + Math.cos(now * 0.00054) * H * 0.12;
    }
    light.x += (light.tx - light.x) * 0.09;
    light.y += (light.ty - light.y) * 0.09;

    for (let i = ripples.length - 1; i >= 0; i--) {
      if (now - ripples[i].t0 > 1500) ripples.splice(i, 1);
    }

    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(baseCanvas, 0, 0);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    if (glowCanvas) {
      ctx.drawImage(glowCanvas, light.x - GLOW_R, light.y - GLOW_R);
    }

    // Spatial culling: only touch tiles near the spotlight, active ripples, or currently fading
    addCandidatesInBox(light.x - RADIUS, light.x + RADIUS, light.y - RADIUS, light.y + RADIUS, activeSet);
    for (let i = 0; i < ripples.length; i++) {
      const rp = ripples[i];
      const rad = (now - rp.t0) * 1.05 + 75;
      addCandidatesInBox(rp.x - rad, rp.x + rad, rp.y - rad, rp.y + rad, activeSet);
    }

    const half = SIZE / 2;
    for (const idx of activeSet) {
      const t = tiles[idx];
      if (!t) {
        activeSet.delete(idx);
        continue;
      }
      const dx = t.cx - light.x;
      const dy = t.cy - light.y;
      const dSq = dx * dx + dy * dy;
      let target = dSq < RADIUS_SQ ? Math.pow(1 - Math.sqrt(dSq) / RADIUS, 1.55) : 0;

      for (let i = 0; i < ripples.length; i++) {
        const rp = ripples[i];
        const age = now - rp.t0;
        const radius = age * 1.05;
        const rdx = t.cx - rp.x;
        const rdy = t.cy - rp.y;
        const band = Math.abs(Math.sqrt(rdx * rdx + rdy * rdy) - radius);
        if (band < 70) {
          const rVal = (1 - band / 70) * (1 - age / 1500) * rp.s;
          if (rVal > target) target = rVal;
        }
      }

      t.v += (target - t.v) * (target > t.v ? 0.34 : 0.1);
      if (t.v < 0.015) {
        t.v = 0;
        if (target === 0) activeSet.delete(idx);
        continue;
      }

      if (!spritesReady) continue;
      const sprite = sprites[t.g];
      if (!sprite) continue;

      // Vertical edge fade matching base grid
      let edgeFade = 1;
      if (t.cy < 130) edgeFade = Math.max(0, t.cy / 130);
      else if (t.cy > H * 0.58) edgeFade = Math.max(0, 1 - (t.cy - H * 0.58) / (H * 0.36));
      const alpha = Math.min(t.v * 0.92, 0.88) * edgeFade;
      if (alpha < 0.01) continue;

      const s = 1 + t.v * 0.08;
      const drawSize = SIZE * s;
      const drawOffset = (drawSize - SIZE) * 0.5;
      ctx.globalAlpha = alpha;
      ctx.drawImage(sprite, t.x - drawOffset, t.y - drawOffset, drawSize, drawSize);
    }
    ctx.globalAlpha = 1;

    requestAnimationFrame(frame);
  }

  function start() {
    if (running || !visible || reduce || document.hidden) return;
    running = true;
    requestAnimationFrame(frame);
  }

  function drawStatic() {
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    if (baseCanvas) ctx.drawImage(baseCanvas, 0, 0);
  }

  hero.addEventListener(
    "pointermove",
    (e) => {
      light.tx = e.clientX - heroRect.left;
      light.ty = e.clientY - heroRect.top;
      lastPointer = performance.now();
    },
    { passive: true }
  );
  hero.addEventListener("pointerdown", (e) => {
    if (e.target.closest(".launcher, a, button")) return;
    refreshHeroRect();
    ripple(e.clientX - heroRect.left, e.clientY - heroRect.top);
  });

  window.addEventListener("scroll", refreshHeroRect, { passive: true });
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) running = false;
    else start();
  });

  new IntersectionObserver(([entry]) => {
    visible = entry.isIntersecting;
    if (visible) {
      refreshHeroRect();
      start();
    } else {
      running = false;
    }
  }).observe(hero);

  let resizeTimer;
  window.addEventListener(
    "resize",
    () => {
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(() => {
        build();
        if (reduce) drawStatic();
      }, 150);
    },
    { passive: true }
  );

  function boot() {
    build();
    if (reduce) drawStatic();
    else {
      start();
      setTimeout(() => ripple(W / 2, H * 0.22, 0.95), 280);
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot, { once: true });
  } else {
    boot();
  }

  window.heroField = {
    rippleFrom(el, strength = 1) {
      if (!el || !visible) return;
      refreshHeroRect();
      const r = el.getBoundingClientRect();
      ripple(r.left + r.width / 2 - heroRect.left, r.top + r.height / 2 - heroRect.top, strength);
    },
  };
})();
