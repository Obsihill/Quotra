let anchored = false, defaultX, defaultY;
let bar = null, motion = null, deadline = 0;
// Let the compositor paint a transparent frame before minimizing.
let hidingSince = null, normalOpacity = 1;
function cancelHide() {
    if (hidingSince !== null) bar.opacity = normalOpacity;
    hidingSince = null;
}
const timer = new QTimer();
timer.interval = 40;

function shake(x, top, screen, now) {
    if (top < 0 || top > 32) { motion = null; return false; }
    if (!motion || motion.screen !== screen || now < motion.start || now - motion.start > 950) {
        motion = {screen, start: now, peak: x, dir: 0, legs: 0};
        return false;
    }
    const dx = x - motion.peak;
    if (motion.dir * dx > 0) motion.peak = x;
    else if (Math.abs(dx) >= 55) {
        motion.dir = Math.sign(dx);
        motion.peak = x;
        if (++motion.legs >= 3) { motion = null; return true; }
    }
    return false;
}

function tick(p, now) {
    if (!bar) return;
    if (!bar.skipTaskbar) bar.skipTaskbar = true;
    const f = bar.frameGeometry;
    // A drag or the app's saved-position restore replaces automatic placement.
    if (f.x !== defaultX || f.y !== defaultY) anchored = true;
    if (!anchored && bar.output && !bar.move && !bar.resize && !bar.minimized) {
        const a = bar.output.geometry;
        const left = Math.round(a.x+(a.width-f.width)/2);
        if (left !== f.x) {
            defaultX = left;
            bar.frameGeometry = {x:left,y:a.y,width:f.width,height:f.height};
        }
    }
    if (bar.minimized) {
        const output = workspace.screens.find(s => {
            const g = s.geometry;
            return p.x >= g.x && p.x < g.x + g.width && p.y >= g.y && p.y < g.y + g.height;
        });
        if (!output || !shake(p.x, p.y - output.geometry.y, output.name, now)) return;
        const g = output.geometry;
        if (!anchored) {
            defaultX = Math.round(g.x + (g.width - f.width) / 2);
            defaultY = g.y;
            bar.frameGeometry = {x:defaultX, y:defaultY, width:f.width, height:f.height};
        }
        bar.keepAbove = true;
        cancelHide();
        bar.minimized = false;
        workspace.raiseWindow(bar);
        deadline = now + 2000;
        return;
    }
    motion = null;
    const near = p.x >= f.x-8 && p.x < f.x+f.width+8 && p.y >= f.y-8 && p.y < f.y+f.height+8;
    const overPopup = workspace.windowList().some(w => {
        if (w === bar || w.pid !== bar.pid || w.minimized ||
            !(w.popupWindow || w.dialog || w.transientFor === bar)) return false;
        const r = w.frameGeometry;
        return p.x >= r.x && p.x < r.x+r.width && p.y >= r.y && p.y < r.y+r.height;
    });
    if (near || bar.move || bar.resize || overPopup) {
        cancelHide();
        deadline = now + 2000;
    } else if (now >= deadline) {
        if (hidingSince === null) {
            normalOpacity = bar.opacity || 1;
            bar.opacity = 0;
            hidingSince = now;
        } else if (now - hidingSince >= 80) {
            bar.minimized = true;
        }
    }
}
function attach(w) {
    if (bar || w.resourceClass !== "quotra-linux" || !w.normalWindow || !w.minimizable) return;
    bar = w;
    w.skipTaskbar = true;
    if (!w.opacity) w.opacity = 1;
    hidingSince = null;
    let width = w.frameGeometry.width;
    function center(area) {
        w.frameGeometry = {x:Math.round(area.x + (area.width-width)/2), y:area.y, width:width, height:w.frameGeometry.height};
    }
    anchored = w.minimized;
    if (!anchored) center((workspace.activeScreen || w.output).geometry);
    defaultX = w.frameGeometry.x;
    defaultY = w.frameGeometry.y;
    deadline = Date.now() + 2000;
    w.minimizedChanged.connect(() => {
        if (w !== bar) return;
        w.skipTaskbar = true;
        if (!w.minimized) cancelHide();
        motion = null; deadline = Date.now() + 2000; });
    timer.start();
}
timer.timeout.connect(() => tick(workspace.cursorPos, Date.now()));
workspace.windowAdded.connect(attach);
workspace.windowRemoved.connect(w => {
    if (w === bar) { timer.stop(); bar = null; motion = null; }
});
workspace.windowList().forEach(attach);
