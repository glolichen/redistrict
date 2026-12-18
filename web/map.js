// The map: precinct outlines on a canvas, filled by district.
//
// Shapes arrive as TopoJSON, where neighbours share each stretch of border
// (an "arc"). That makes district lines easy: an arc is on a district line
// exactly when the precincts on its two sides are in different districts.

const INK = "#191919";
const BORDER = "#000000";
// Highways: a light line inside a dark one, so they show on any fill and
// are not mistaken for the black district lines.
const ROAD = "#ffd65c";
const ROAD_EDGE = "rgba(64, 44, 0, 0.7)";
// Routes below motorway rank are drawn once a pixel covers less than this many metres.
const MINOR_ROADS_BELOW = 450;
const EARTH_RADIUS = 6371000;
// A view with more line segments than this is too slow to redraw on every
// frame of a drag or zoom; it is redrawn once the map has rested this long.
const HEAVY_LINES = 12000;
const SETTLE_MS = 180;
const EMPTY = "#e7e7e7";
const FONT = "system-ui, -apple-system, 'Segoe UI', sans-serif";
// Labels get a white outline so that they read over the darkest districts.
// The line is centred on the letter's edge, so half its width shows: under
// a pixel for a place name, which is set in semi-bold so that it holds up
// with so little behind it (bold, where the font has no semi-bold).
const HALO = "#ffffff";
const NAME_FONT = `600 11.5px ${FONT}`;
const NAME_HALO = 1.5;
const NUMBER_HALO = 2.4;
// How many of a state's biggest places get space before district numbers do.
const MAJOR_PLACES = 6;

/** True when a box overlaps none of the boxes already taken. */
const clear = (b, taken) => !taken.some((o) => b[0] < o[2] && b[2] > o[0] && b[1] < o[3] && b[3] > o[1]);

const mercatorY = (lat) => -Math.log(Math.tan(Math.PI / 4 + (lat * Math.PI) / 360));

export class DistrictMap {
  constructor(canvas, tip) {
    this.canvas = canvas;
    this.tip = tip;
    this.ctx = canvas.getContext("2d");
    this.view = { k: 1, x: 0, y: 0 };
    this.units = 0;
    this.plan = null;
    this.hoverDistrict = -1;
    this.fitted = true;
    this._pointer = null;
    this.places = [];
    this.showPlaces = true;
    this.showUnits = true;
    this.showRoads = false;
    this.roads = null;
    /** Called with a unit index; returns the tooltip text for it. */
    this.describe = () => "";
    /** Called with the hovered district, or -1. */
    this.onHover = () => {};
    this._frame = 0;
    this._moved = 0;
    this._segments = 0;
    this._listen();
  }

  /** `ids` gives the order of units in every plan. */
  setShapes(topo, ids) {
    const object = Object.values(topo.objects)[0];
    const [sx, sy] = topo.transform.scale;
    const [tx, ty] = topo.transform.translate;
    // Arcs are stored as steps from point to point. A state lying across the
    // 180th meridian (Alaska) has its far-west islands at positive
    // longitudes; move those next to the rest.
    let east = -Infinity;
    for (const arc of topo.arcs) {
      let x = 0;
      for (const p of arc) east = Math.max(east, (x += p[0]) * sx + tx);
    }
    const wraps = tx < -90 && east > 90;
    this.wraps = wraps;
    // Arcs meet only at their ends. Numbering those meeting points lets an
    // outline be walked from one arc to the next (see _rings).
    const corners = new Map();
    const corner = (x, y) => {
      const key = x * 4194304 + y;
      let id = corners.get(key);
      if (id === undefined) corners.set(key, (id = corners.size));
      return id;
    };
    this.arcEnds = new Int32Array(2 * topo.arcs.length);
    const arcs = topo.arcs.map((arc, a) => {
      const pts = new Float64Array(arc.length * 2);
      let x = 0;
      let y = 0;
      arc.forEach((p, i) => {
        x += p[0];
        y += p[1];
        if (i === 0) this.arcEnds[2 * a] = corner(x, y);
        let lon = x * sx + tx;
        if (wraps && lon > 0) lon -= 360;
        pts[2 * i] = (lon * Math.PI) / 180;
        pts[2 * i + 1] = mercatorY(y * sy + ty);
      });
      this.arcEnds[2 * a + 1] = corner(x, y);
      return pts;
    });
    this._mark = new Int32Array(arcs.length);
    this._round = 0;

    const n = ids.length;
    const index = new Map(ids.map((id, i) => [id, i]));
    this.units = n;
    this.unitPaths = new Array(n).fill(null);
    this.boxes = new Float64Array(4 * n);
    this.centres = new Float64Array(2 * n);
    this.arcs = arcs;
    this.arcUnits = new Int32Array(2 * arcs.length).fill(-1);
    const bounds = [Infinity, Infinity, -Infinity, -Infinity];
    let missing = n;

    for (const g of object.geometries) {
      const u = index.get(String(g.properties?.id));
      if (u === undefined || !g.arcs) continue;
      const polygons = g.type === "Polygon" ? [g.arcs] : g.arcs;
      const path = new Path2D();
      const box = [Infinity, Infinity, -Infinity, -Infinity];
      let largest = -1;
      for (const polygon of polygons) {
        const part = [Infinity, Infinity, -Infinity, -Infinity];
        for (const ring of polygon) {
          let started = false;
          for (const ref of ring) {
            const a = ref < 0 ? ~ref : ref;
            const pts = arcs[a];
            const count = pts.length / 2;
            if (this.arcUnits[2 * a] === -1) this.arcUnits[2 * a] = u;
            else this.arcUnits[2 * a + 1] = u;
            // Each arc starts where the one before it ended.
            for (let j = started ? 1 : 0; j < count; j++) {
              const i = ref < 0 ? count - 1 - j : j;
              const px = pts[2 * i];
              const py = pts[2 * i + 1];
              if (started) path.lineTo(px, py);
              else path.moveTo(px, py);
              started = true;
              if (px < part[0]) part[0] = px;
              if (py < part[1]) part[1] = py;
              if (px > part[2]) part[2] = px;
              if (py > part[3]) part[3] = py;
            }
          }
          path.closePath();
        }
        const size = (part[2] - part[0]) * (part[3] - part[1]);
        if (size > largest) {
          largest = size;
          this.centres[2 * u] = (part[0] + part[2]) / 2;
          this.centres[2 * u + 1] = (part[1] + part[3]) / 2;
        }
        box[0] = Math.min(box[0], part[0]);
        box[1] = Math.min(box[1], part[1]);
        box[2] = Math.max(box[2], part[2]);
        box[3] = Math.max(box[3], part[3]);
      }
      this.unitPaths[u] = path;
      this.boxes.set(box, 4 * u);
      for (let i = 0; i < 2; i++) {
        bounds[i] = Math.min(bounds[i], box[i]);
        bounds[i + 2] = Math.max(bounds[i + 2], box[i + 2]);
      }
      missing--;
    }

    this.bounds = bounds;
    this.inner = new Path2D();
    this.outer = new Path2D();
    const edge = [];
    for (let a = 0; a < arcs.length; a++) {
      if (this.arcUnits[2 * a] === -1) continue;
      if (this.arcUnits[2 * a + 1] === -1) edge.push(a);
      this._trace(this.arcUnits[2 * a + 1] === -1 ? this.outer : this.inner, a);
    }
    this.everything = this._area(edge, () => true);
    // Typical width of one unit, to decide when precinct lines are worth drawing.
    this.unitSize = Math.sqrt(((bounds[2] - bounds[0]) * (bounds[3] - bounds[1])) / Math.max(n, 1));
    this.plan = null;
    this.hoverDistrict = -1;
    this.places = [];
    this.roads = null;
    this._linesChanged();
    this.fit();
    return { missing };
  }

  /**
   * Names to write on the map: [name, longitude, latitude] each, most
   * important first. As many are drawn as fit without touching each other.
   * Call after setShapes.
   */
  setPlaces(list) {
    this.places = list.map(([name, lon, lat]) => ({
      name,
      x: ((this.wraps && lon > 0 ? lon - 360 : lon) * Math.PI) / 180,
      y: mercatorY(lat),
      width: 0,
    }));
    this.redraw();
  }

  /**
   * Highways to draw: TopoJSON whose features carry a class `c`, 0 for
   * motorways and 1 for other numbered routes. Call after setShapes.
   */
  setRoads(topo) {
    this.roads = this._lines(topo, (g) => (g.properties?.c === 0 ? 0 : 1), 2);
    this._linesChanged();
    this.redraw();
  }

  /**
   * Read line features into `count` classes, `classOf` saying which one a
   * feature belongs to. Each class is a list of stretches, every stretch
   * its points and the box around them, so that a drawing can skip what is
   * off screen. Returns null if there is nothing to read.
   */
  _lines(topo, classOf, count) {
    const object = topo?.objects && Object.values(topo.objects)[0];
    if (!object || !topo.transform) return null;
    const [sx, sy] = topo.transform.scale;
    const [tx, ty] = topo.transform.translate;
    // Where two features share a stretch, it goes to the lower class.
    const rank = new Int8Array(topo.arcs.length).fill(-1);
    for (const g of object.geometries ?? []) {
      const c = classOf(g);
      const lines = g.type === "LineString" ? [g.arcs] : g.type === "MultiLineString" ? g.arcs : [];
      for (const ref of lines.flat()) {
        const a = ref < 0 ? ~ref : ref;
        if (rank[a] === -1 || c < rank[a]) rank[a] = c;
      }
    }
    const classes = Array.from({ length: count }, () => []);
    topo.arcs.forEach((arc, a) => {
      if (rank[a] === -1 || arc.length < 2) return;
      const pts = new Float64Array(2 * arc.length);
      const box = [Infinity, Infinity, -Infinity, -Infinity];
      let x = 0;
      let y = 0;
      arc.forEach((p, i) => {
        x += p[0];
        y += p[1];
        let lon = x * sx + tx;
        if (this.wraps && lon > 0) lon -= 360;
        const px = (pts[2 * i] = (lon * Math.PI) / 180);
        const py = (pts[2 * i + 1] = mercatorY(y * sy + ty));
        if (px < box[0]) box[0] = px;
        if (py < box[1]) box[1] = py;
        if (px > box[2]) box[2] = px;
        if (py > box[3]) box[3] = py;
      });
      classes[rank[a]].push({ pts, box });
    });
    return classes;
  }

  /**
   * Stretches of line as they are worth drawing in the current view: only
   * those on screen, and no detail finer than about half a pixel.
   */
  _inView(stretches, width, height) {
    const { k, x, y } = this.view;
    const [x0, y0, x1, y1] = [-x / k, -y / k, (width - x) / k, (height - y) / k];
    const step = 0.6 / k;
    const path = new Path2D();
    for (const { pts, box } of stretches) {
      if (box[2] < x0 || box[0] > x1 || box[3] < y0 || box[1] > y1) continue;
      let lx = pts[0];
      let ly = pts[1];
      path.moveTo(lx, ly);
      const last = pts.length - 2;
      for (let i = 2; i <= last; i += 2) {
        const px = pts[i];
        const py = pts[i + 1];
        if (i < last && Math.abs(px - lx) < step && Math.abs(py - ly) < step) continue;
        path.lineTo(px, py);
        this._segments++;
        lx = px;
        ly = py;
      }
    }
    return path;
  }

  /** The picture of the roads no longer matches what should be shown. */
  _linesChanged() {
    if (this._layer) this._layer.view = null;
  }

  /**
   * Roads are kept as a picture of their own. They do not change with the
   * plan, so most redraws only paste the picture. Where there are a great
   * many roads in view, the picture is pasted stretched to fit while the
   * map is being moved, and drawn properly once it rests.
   */
  _pasteLines(ctx, dpr) {
    const layer = (this._layer ??= { canvas: document.createElement("canvas"), view: null, heavy: false });
    const { view } = this;
    const sized = layer.canvas.width === this.canvas.width && layer.canvas.height === this.canvas.height;
    const was = sized ? layer.view : null;
    if (!was || was.k !== view.k || was.x !== view.x || was.y !== view.y) {
      clearTimeout(this._settle);
      if (was && layer.heavy && performance.now() - this._moved < SETTLE_MS) {
        const s = view.k / was.k;
        ctx.setTransform(s, 0, 0, s, (view.x - was.x * s) * dpr, (view.y - was.y * s) * dpr);
        ctx.drawImage(layer.canvas, 0, 0);
        this._settle = setTimeout(() => this.redraw(), SETTLE_MS);
        return;
      }
      this._drawLines(layer);
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.drawImage(layer.canvas, 0, 0);
  }

  _drawLines(layer) {
    const { width, height } = this._size();
    const k = this.view.k;
    layer.canvas.width = this.canvas.width; // setting the size also wipes it
    layer.canvas.height = this.canvas.height;
    const ctx = layer.canvas.getContext("2d");
    this._world(ctx);
    ctx.lineJoin = "bevel";
    ctx.lineCap = "butt";
    this._segments = 0;
    const cased = (path, edge, core, w) => {
      ctx.strokeStyle = edge;
      ctx.lineWidth = (w + 1.3) / k;
      ctx.stroke(path);
      ctx.strokeStyle = core;
      ctx.lineWidth = w / k;
      ctx.stroke(path);
    };
    if (this.showRoads && this.roads) {
      // Lesser routes join in once zoomed in, and go first so that motorways cross over them.
      if (EARTH_RADIUS / k < MINOR_ROADS_BELOW) cased(this._inView(this.roads[1], width, height), ROAD_EDGE, ROAD, 0.9);
      cased(this._inView(this.roads[0], width, height), ROAD_EDGE, ROAD, 1.6);
    }
    layer.view = { ...this.view };
    layer.heavy = this._segments > HEAVY_LINES;
  }

  setRoadsShown(shown) {
    this.showRoads = shown;
    this._linesChanged();
    this.redraw();
  }

  setPlacesShown(shown) {
    this.showPlaces = shown;
    this.redraw();
  }

  /** Whether to draw the lines between units when zoomed in far enough to tell them apart. */
  setUnitsShown(shown) {
    this.showUnits = shown;
    this.redraw();
  }

  /** `assign[u]` is unit u's district; `colors[d]` is district d's fill. */
  setPlan(assign, colors) {
    if (!assign) {
      this.plan = null;
      this.hoverDistrict = -1;
      this.tip.hidden = true;
      this.redraw();
      return;
    }
    const k = colors.length;
    const boxes = Array.from({ length: k }, () => [Infinity, Infinity, -Infinity, -Infinity]);
    const sums = new Float64Array(3 * k);
    for (let u = 0; u < this.units; u++) {
      const d = assign[u];
      if (!this.unitPaths[u] || d >= k) continue;
      const b = boxes[d];
      b[0] = Math.min(b[0], this.boxes[4 * u]);
      b[1] = Math.min(b[1], this.boxes[4 * u + 1]);
      b[2] = Math.max(b[2], this.boxes[4 * u + 2]);
      b[3] = Math.max(b[3], this.boxes[4 * u + 3]);
      sums[3 * d] += this.centres[2 * u];
      sums[3 * d + 1] += this.centres[2 * u + 1];
      sums[3 * d + 2] += 1;
    }
    // Label each district at the unit nearest its middle, so the number
    // always sits inside the district however it bends.
    const labels = new Float64Array(2 * k);
    const nearest = new Float64Array(k).fill(Infinity);
    for (let u = 0; u < this.units; u++) {
      const d = assign[u];
      if (!this.unitPaths[u] || d >= k) continue;
      const dx = this.centres[2 * u] - sums[3 * d] / sums[3 * d + 2];
      const dy = this.centres[2 * u + 1] - sums[3 * d + 1] / sums[3 * d + 2];
      if (dx * dx + dy * dy < nearest[d]) {
        nearest[d] = dx * dx + dy * dy;
        labels[2 * d] = this.centres[2 * u];
        labels[2 * d + 1] = this.centres[2 * u + 1];
      }
    }
    // Every arc with different districts on its two sides is part of both
    // districts' outlines, and of the district lines unless it is the
    // state's own edge.
    const lines = new Path2D();
    const edges = Array.from({ length: k }, () => []);
    for (let a = 0; a < this.arcs.length; a++) {
      const u = this.arcUnits[2 * a];
      if (u === -1) continue;
      const v = this.arcUnits[2 * a + 1];
      const du = assign[u];
      const dv = v === -1 ? -1 : assign[v];
      if (du === dv) continue;
      if (du < k) edges[du].push(a);
      if (dv >= 0 && dv < k) edges[dv].push(a);
      if (dv >= 0) this._trace(lines, a);
    }
    const fills = edges.map((list, d) => this._area(list, (u) => assign[u] === d));
    this.plan = { assign, colors, fills, boxes, labels, lines };
    this._hover(); // the plan may have changed under a resting pointer
    this.redraw();
  }

  /** New fills for the plan already on show. */
  setColors(colors) {
    if (!this.plan) return;
    this.plan.colors = colors;
    this.redraw();
  }

  /** Mark a district from outside the map (say, a hovered table row). */
  highlight(district) {
    if (district === this.hoverDistrict) return;
    this.hoverDistrict = district;
    this.redraw();
  }

  fit() {
    const { width, height } = this._size();
    const [x0, y0, x1, y1] = this.bounds ?? [0, 0, 1, 1];
    const pad = 16;
    const k = Math.min((width - 2 * pad) / (x1 - x0), (height - 2 * pad) / (y1 - y0));
    this.view = { k, x: (width - k * (x0 + x1)) / 2, y: (height - k * (y0 + y1)) / 2 };
    this.fitted = true;
    this.redraw();
  }

  redraw() {
    if (this._frame) return;
    this._frame = requestAnimationFrame(() => {
      this._frame = 0;
      this._draw();
    });
  }

  _size() {
    const r = this.canvas.getBoundingClientRect();
    return { width: Math.max(r.width, 1), height: Math.max(r.height, 1) };
  }

  _trace(path, a) {
    const pts = this.arcs[a];
    path.moveTo(pts[0], pts[1]);
    for (let i = 2; i < pts.length; i += 2) path.lineTo(pts[i], pts[i + 1]);
  }

  /**
   * The shape to fill for a group of units, given the arcs on the group's
   * edge. Filling one outline is far less work than filling every unit, and
   * leaves no hairline gaps between them. `seams` is set on the rare shape
   * that has to be filled unit by unit after all.
   */
  _area(edge, has) {
    const outline = this._rings(edge);
    if (outline) return { path: outline, edge: outline, seams: false };
    const path = new Path2D();
    for (let u = 0; u < this.units; u++) if (this.unitPaths[u] && has(u)) path.addPath(this.unitPaths[u]);
    const around = new Path2D();
    for (const a of edge) this._trace(around, a);
    return { path, edge: around, seams: true };
  }

  /**
   * Join arcs, given in no particular order, end to end into closed rings.
   * Where more than two meet at a corner it does not matter which pair is
   * joined: an even-odd fill comes out the same. Returns null if the arcs do
   * not close up, which only damaged shapes would cause.
   */
  _rings(list) {
    const ends = this.arcEnds;
    const mark = this._mark;
    const round = ++this._round;
    const at = new Map(); // corner -> the arcs that end there
    for (const a of list) {
      for (const c of [ends[2 * a], ends[2 * a + 1]]) {
        const there = at.get(c);
        if (there) there.push(a);
        else at.set(c, [a]);
      }
    }
    const path = new Path2D();
    const add = (a, backward, fresh) => {
      const pts = this.arcs[a];
      const count = pts.length / 2;
      for (let j = fresh ? 0 : 1; j < count; j++) {
        const i = backward ? count - 1 - j : j;
        if (j === 0) path.moveTo(pts[2 * i], pts[2 * i + 1]);
        else path.lineTo(pts[2 * i], pts[2 * i + 1]);
      }
    };
    for (const first of list) {
      if (mark[first] === round) continue;
      mark[first] = round;
      add(first, false, true);
      const home = ends[2 * first];
      let here = ends[2 * first + 1];
      while (here !== home) {
        const choices = at.get(here);
        let next = -1;
        while (choices.length && next < 0) {
          const a = choices.pop();
          if (mark[a] !== round) next = a;
        }
        if (next < 0) return null;
        mark[next] = round;
        const backward = ends[2 * next] !== here;
        add(next, backward, false);
        here = ends[2 * next + (backward ? 0 : 1)];
      }
      path.closePath();
    }
    return path;
  }

  _world(ctx) {
    const dpr = window.devicePixelRatio || 1;
    const { k, x, y } = this.view;
    ctx.setTransform(k * dpr, 0, 0, k * dpr, x * dpr, y * dpr);
  }

  _draw() {
    const { ctx, canvas } = this;
    const dpr = window.devicePixelRatio || 1;
    const { width, height } = this._size();
    if (canvas.width !== Math.round(width * dpr) || canvas.height !== Math.round(height * dpr)) {
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    if (!this.units) return;
    const k = this.view.k;
    this._world(ctx);
    ctx.lineJoin = "round";
    ctx.lineCap = "round";

    const fill = (area, color) => {
      ctx.fillStyle = color;
      ctx.fill(area.path, "evenodd");
      if (!area.seams) return;
      // Filled unit by unit: a hairline in the same colour closes the gaps.
      ctx.strokeStyle = color;
      ctx.lineWidth = 1 / k;
      ctx.stroke(area.path);
    };
    if (this.plan) this.plan.fills.forEach((area, d) => fill(area, this.plan.colors[d]));
    else fill(this.everything, EMPTY);
    if (this.showUnits && this.unitSize * k > 14) {
      ctx.strokeStyle = "rgba(0, 0, 0, 0.18)";
      ctx.lineWidth = 0.5 / k;
      ctx.stroke(this.inner);
    }
    if (this.showRoads && this.roads) {
      this._pasteLines(ctx, dpr);
      this._world(ctx);
    }
    ctx.strokeStyle = BORDER;
    ctx.lineWidth = 1 / k;
    ctx.stroke(this.outer);

    // Space already taken by a label, so that no two overlap.
    const taken = [];
    if (this.plan) {
      ctx.lineWidth = 1.5 / k;
      ctx.stroke(this.plan.lines);
      if (this.hoverDistrict >= 0 && this.hoverDistrict < this.plan.colors.length) {
        ctx.lineWidth = 3.5 / k;
        ctx.stroke(this.plan.fills[this.hoverDistrict].edge);
      }
    }

    // Labels, in order of who gets first pick of the space: the few biggest
    // cities, then district numbers, then every other place name.
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.textBaseline = "middle";
    const [x0, y0, x1, y1] = this.bounds;
    const zoom = k / Math.min((width - 32) / (x1 - x0), (height - 32) / (y1 - y0));
    // Only the largest places are in the running when the whole state is in
    // view; more join as the reader zooms in.
    const considered = this.showPlaces ? Math.round(Math.max(40, this.places.length * 0.06) * zoom * zoom) : 0;
    // Enough names to find your way, few enough that the districts stay the subject.
    const room = Math.round((width * height) / 15000);
    const names = this._placeNames(ctx, taken, width, height, 0, Math.min(MAJOR_PLACES, considered), room);

    if (this.plan) {
      // District numbers, wherever the district is big enough on screen to hold one.
      ctx.font = `700 13px ${FONT}`;
      ctx.textAlign = "center";
      ctx.lineJoin = "round";
      ctx.lineWidth = NUMBER_HALO;
      ctx.strokeStyle = HALO;
      ctx.fillStyle = INK;
      this.plan.boxes.forEach((b, d) => {
        if ((b[2] - b[0]) * k < 26 || (b[3] - b[1]) * k < 20) return;
        const px = this.plan.labels[2 * d] * k + this.view.x;
        const py = this.plan.labels[2 * d + 1] * k + this.view.y;
        const box = [px - 14, py - 11, px + 14, py + 11];
        if (!clear(box, taken)) return;
        taken.push(box);
        ctx.strokeText(String(d + 1), px, py);
        ctx.fillText(String(d + 1), px, py);
      });
    }

    names.push(...this._placeNames(ctx, taken, width, height, MAJOR_PLACES, considered, room - names.length));
    ctx.font = NAME_FONT;
    ctx.lineJoin = "round";
    ctx.strokeStyle = HALO;
    ctx.fillStyle = "#222222";
    for (const [name, px, py, align, tx, ty] of names) {
      ctx.textAlign = align;
      ctx.lineWidth = NAME_HALO;
      ctx.strokeText(name, tx, ty);
      ctx.fillText(name, tx, ty);
      ctx.beginPath();
      ctx.arc(px, py, 2.25, 0, 2 * Math.PI);
      ctx.lineWidth = 1;
      ctx.stroke();
      ctx.fill();
    }
  }

  /**
   * Find space for places[from..to), biggest first: each is a dot with its
   * name beside it, on whichever side is free. A place with no free side is
   * left out. Returns what to draw and marks the space as taken.
   */
  _placeNames(ctx, taken, width, height, from, to, room) {
    const { k, x, y } = this.view;
    const inside = (b) => b[0] >= 0 && b[1] >= 0 && b[2] <= width && b[3] <= height;
    ctx.font = NAME_FONT;
    const placed = [];
    for (let i = from; i < Math.min(to, this.places.length) && placed.length < room; i++) {
      const p = this.places[i];
      const px = p.x * k + x;
      const py = p.y * k + y;
      const dot = [px - 4, py - 4, px + 4, py + 4];
      if (!inside(dot) || !clear(dot, taken)) continue;
      p.width ||= ctx.measureText(p.name).width;
      const w = p.width + 6;
      // Right of the dot, left of it, above, below.
      const spot = [
        ["left", px + 6, py, [px + 3, py - 8, px + 6 + w, py + 8]],
        ["right", px - 6, py, [px - 6 - w, py - 8, px - 3, py + 8]],
        ["center", px, py - 11, [px - w / 2, py - 19, px + w / 2, py - 4]],
        ["center", px, py + 11, [px - w / 2, py + 4, px + w / 2, py + 19]],
      ].find((s) => inside(s[3]) && clear(s[3], taken));
      if (!spot) continue;
      taken.push(dot, spot[3]);
      placed.push([p.name, px, py, spot[0], spot[1], spot[2]]);
    }
    return placed;
  }

  /** Refresh the tooltip and highlight for wherever the pointer last was. */
  _hover() {
    if (!this._pointer) return;
    const [px, py] = this._pointer;
    const u = this._unitAt(px, py);
    const text = u >= 0 ? this.describe(u) : "";
    const district = u >= 0 && this.plan ? this.plan.assign[u] : -1;
    if (text) {
      this.tip.textContent = text;
      this.tip.hidden = false;
      const { width } = this._size();
      const flip = px > width - this.tip.offsetWidth - 24;
      this.tip.style.left = `${flip ? px - this.tip.offsetWidth - 12 : px + 12}px`;
      this.tip.style.top = `${Math.max(py - this.tip.offsetHeight - 8, 4)}px`;
    } else {
      this.tip.hidden = true;
    }
    if (district !== this.hoverDistrict) {
      this.highlight(district);
      this.onHover(district);
    }
  }

  /** The unit under a point given in CSS pixels from the canvas corner, or -1. */
  _unitAt(px, py) {
    if (!this.units) return -1;
    const dpr = window.devicePixelRatio || 1;
    const wx = (px - this.view.x) / this.view.k;
    const wy = (py - this.view.y) / this.view.k;
    this._world(this.ctx);
    for (let u = 0; u < this.units; u++) {
      const i = 4 * u;
      if (wx < this.boxes[i] || wy < this.boxes[i + 1] || wx > this.boxes[i + 2] || wy > this.boxes[i + 3]) continue;
      if (this.unitPaths[u] && this.ctx.isPointInPath(this.unitPaths[u], px * dpr, py * dpr, "evenodd")) return u;
    }
    return -1;
  }

  _listen() {
    const c = this.canvas;
    let drag = null;
    const at = (e) => {
      const r = c.getBoundingClientRect();
      return [e.clientX - r.left, e.clientY - r.top];
    };
    const hover = (e) => {
      this._pointer = at(e);
      this._hover();
    };
    c.addEventListener("pointerdown", (e) => {
      drag = { id: e.pointerId, from: at(e), x: this.view.x, y: this.view.y };
      c.setPointerCapture(e.pointerId);
    });
    c.addEventListener("pointermove", (e) => {
      if (drag && drag.id === e.pointerId) {
        const [px, py] = at(e);
        this.view.x = drag.x + px - drag.from[0];
        this.view.y = drag.y + py - drag.from[1];
        this.fitted = false;
        this._moved = performance.now();
        this._pointer = null;
        this.tip.hidden = true;
        this.redraw();
      } else if (e.pointerType === "mouse" || e.pointerType === "pen") {
        hover(e);
      }
    });
    const release = (e) => {
      if (!drag || drag.id !== e.pointerId) return;
      const [px, py] = at(e);
      const moved = Math.hypot(px - drag.from[0], py - drag.from[1]);
      drag = null;
      // A tap that did not move is how touch screens ask "what is this?".
      if (moved < 4 && e.type === "pointerup") hover(e);
    };
    c.addEventListener("pointerup", release);
    c.addEventListener("pointercancel", release);
    c.addEventListener("pointerleave", () => {
      if (drag) return;
      this._pointer = null;
      this.tip.hidden = true;
      if (this.hoverDistrict !== -1) {
        this.highlight(-1);
        this.onHover(-1);
      }
    });
    c.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        const [px, py] = at(e);
        const factor = Math.exp(-e.deltaY * (e.deltaMode === 1 ? 0.05 : 0.0015));
        this.zoomAt(px, py, factor);
      },
      { passive: false },
    );
    c.addEventListener("dblclick", () => this.fit());
    // Until the reader moves the map themselves, keep the whole state in view.
    new ResizeObserver(() => (this.fitted ? this.fit() : this.redraw())).observe(c);
  }

  zoomAt(px, py, factor) {
    const { width, height } = this._size();
    const [x0, y0, x1, y1] = this.bounds ?? [0, 0, 1, 1];
    const fitK = Math.min(width / (x1 - x0), height / (y1 - y0));
    const k = Math.min(Math.max(this.view.k * factor, fitK * 0.5), fitK * 400);
    const ratio = k / this.view.k;
    this.view = { k, x: px - (px - this.view.x) * ratio, y: py - (py - this.view.y) * ratio };
    this.fitted = false;
    this._moved = performance.now();
    this.tip.hidden = true;
    this.redraw();
  }

  zoomBy(factor) {
    const { width, height } = this._size();
    this.zoomAt(width / 2, height / 2, factor);
  }
}
