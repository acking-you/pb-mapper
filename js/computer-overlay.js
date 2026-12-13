"use strict";

// Local and dependency-free, including when the computer entry point is
// used without the tunnel addon. Keep the palette in roster order, as in
// pb-mapper-desktop-cursors and Flutter's operator_identity.dart.
const palette = ["#B33474", "#986019", "#7146ED", "#007A70", "#1369C4", "#B03F27", "#397126", "#754085"];
const verbs = new Set(["move", "click", "drag", "scroll", "typing", "keys", "accessibility", "focus"]);
const uint = (n) => Number.isInteger(n) && n >= 0 && n <= 0xffffffff;

function place(marker, markers, boxes, w, h) {
  if (!marker.label || h < 26) return "";
  for (const text of [marker.label, `#${marker.id}`]) {
    const width = text.length * 7.2 + 16;
    if (width + 4 > w) continue;
    for (let row = 0; row <= markers.length; row++) {
      const offset = 24 + 25 * row;
      for (const top of [marker.y + offset, marker.y - offset - 22]) {
        const y = Math.max(2, Math.min(h - 24, top));
        for (const left of [marker.x + 22, marker.x - width - 22]) {
          const x = Math.max(2, Math.min(w - width - 2, left));
          if (boxes.some(b => Math.abs(b.y - y) < 24 && b.x + b.width + 2 > x && x + width + 2 > b.x)) continue;
          if (markers.some(m => m.x >= x - 19 && m.x <= x + width + 19 && m.y >= y - 19 && m.y <= y + 41)) continue;
          boxes.push({ x, y, width });
          return `<g transform="translate(${x.toFixed(3)} ${y.toFixed(3)})">` +
            `<rect width="${width.toFixed(1)}" height="22" rx="6" stroke="white"/>` +
            `<text x="8" y="15" font-family="monospace" font-size="12" font-weight="bold" fill="white" textLength="${(width - 16).toFixed(1)}" lengthAdjust="spacingAndGlyphs">${text}</text></g>`;
        }
      }
    }
  }
  return "";
}

// Only validated numbers and fixed strings can enter the SVG. The original
// picture, activity text, machine name and authorization are never accepted.
function renderOperatorOverlay(view, picture, options = {}) {
  const { full_display: display, width, height } = picture ?? {};
  const { showSelf = true, labels = true, coordinates = true, activity = true, elapsedMs = 0 } = options;
  const members = view?.roster?.operators;
  if (!uint(display) || !uint(width) || !width || !uint(height) || !height ||
      !Array.isArray(members) || members.length > palette.length ||
      !Number.isFinite(elapsedMs) || elapsedMs < 0) return null;

  const scale = Math.max(1, height / 900);
  const w = width / scale;
  const h = height / scale;
  const used = new Set();
  const ids = new Set();
  const markers = [];
  for (const member of members) {
    const id = member?.participant;
    if (!uint(id) || !id || ids.has(id)) return null;
    ids.add(id);
    let index = id % palette.length;
    while (used.has(index)) index = (index + 1) % palette.length;
    used.add(index);
    const mine = id === view.me;
    const p = member.position;
    if (!member.connected || !p || p.display !== display || (mine && !showSelf)) continue;
    const { x, y, width: pw, height: ph } = p;
    if (![x, y, pw, ph].every(uint) || x >= pw || y >= ph) return null;
    const { kind, age_ms: age, participant } = member.activity ?? {};
    const hint = activity && participant === id && verbs.has(kind) && uint(age) && age + elapsedMs < 2400;
    const role = member.kind === "agent" ? "Agent" : member.owner ? "Owner" : "Person";
    const label = labels && `${role} #${id}` + (hint ? ` ${kind}` : "") + (coordinates ? `  ${x},${y}` : "");
    markers.push({ x: x * w / pw, y: y * h / ph, id, mine, label, color: palette[index],
      click: hint && kind === "click" && age + elapsedMs < 480 });
  }
  if (!markers.length) return null;

  const boxes = [];
  let svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${w.toFixed(3)} ${h.toFixed(3)}" pointer-events="none">`;
  for (const [i, marker] of markers.entries()) {
    const { id, x, y, color, mine, click } = marker;
    svg += `<g data-participant="${id}" fill="${color}"><g transform="translate(${x.toFixed(3)} ${y.toFixed(3)})" stroke="white" stroke-width="1.5">`;
    if (click) svg += `<circle r="15" fill="none" stroke="${color}" stroke-width="3"/>`;
    if (mine) {
      svg += `<circle r="6" fill="none" stroke-width="5"/><circle r="6" fill="none" stroke="${color}" stroke-width="3"/>`;
    } else {
      const nearby = markers.slice(0, i).filter(m => Math.abs(x - m.x) < 12 && Math.abs(y - m.y) < 12).length;
      const start = y > h - 20 ? (x > w - 20 ? 180 : 270) : (x > w - 20 ? 90 : 0);
      const angle = (nearby * 135 + start) % 360;
      svg += `<path transform="rotate(${angle})" stroke-linejoin="round" d="M0 0 L5 19 L9 13 L14 20 L17 18 L12 11 L19 9 Z"/>`;
    }
    svg += "</g>" + place(marker, markers, boxes, w, h) + "</g>";
  }
  return svg + "</svg>";
}

exports.renderOperatorOverlay = renderOperatorOverlay;
