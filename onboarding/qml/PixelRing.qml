import QtQuick
import MiruEnroll

Item {
    id: root

    property string stage: "positioning"
    property bool faceDetected: false
    property double angleDeg: 0
    property double radius: 0
    property int sectorsMask: 0
    property int sectorsCount: 12
    property var frameImage: null

    property color accentColor: "#29a298"
    property color accentBright: "#2aeddd"
    property color trackColor: "#263840"
    property color surfaceColor: "#002c38"
    property color dangerColor: "#db302d"

    // Exposes live Pixel-style directional prompt derived from the next unfilled arc.
    readonly property int targetSector: computeTargetSector(sectorsMask)
    readonly property double targetAngleDeg: targetSector >= 0 ? (targetSector * 30.0) : 0.0
    readonly property string targetInstruction: sectorInstruction(targetSector)

    width: 320
    height: 320

    readonly property int tickCount: 120
    readonly property int ticksPerSector: 10
    readonly property real discDiameter: 224
    readonly property real trackRadius: 122.0
    readonly property real tickInnerRadius: 118.0
    readonly property real tickOuterRadius: 128.0
    readonly property real arrowRadius: 141.0

    property real completionProgress: (stage === "complete") ? 1.0 : 0.0
    property real checkmarkProgress: 0.0
    property real breathPhase: 0.0
    property double arrowAngleDeg: 0.0
    property real arrowAlpha: (stage === "scanning" && targetSector >= 0) ? 1.0 : 0.0
    property int lastMask: 0

    property var tickValues: []
    property var tickTargets: []
    property var tickDelayMs: []
    property double lastFrameMs: 0

    Behavior on completionProgress {
        NumberAnimation { duration: 380; easing.type: Easing.InOutCubic }
    }
    Behavior on checkmarkProgress {
        NumberAnimation { duration: 340; easing.type: Easing.OutCubic }
    }
    Behavior on arrowAlpha {
        NumberAnimation { duration: 220; easing.type: Easing.OutCubic }
    }

    Timer {
        id: checkmarkDelayTimer
        interval: 220
        repeat: false
        onTriggered: {
            if (root.stage === "complete") {
                root.checkmarkProgress = 1.0
            }
        }
    }

    function computeTargetSector(mask) {
        // Guide in a natural Pixel cardinal-first order, then fill any remaining diagonal arc.
        var order = [0, 3, 6, 9, 1, 2, 4, 5, 7, 8, 10, 11]
        for (var i = 0; i < order.length; i++) {
            var s = order[i]
            if (((mask >> s) & 1) === 0) return s
        }
        return -1
    }

    function sectorInstruction(sec) {
        if (sec < 0) return "Finishing setup…"
        if (sec === 11 || sec === 0 || sec === 1) return "Tilt your head up"
        if (sec === 2 || sec === 3 || sec === 4) return "Turn your head right"
        if (sec === 5 || sec === 6 || sec === 7) return "Tilt your head down"
        return "Turn your head left"
    }

    function shortestDelta(fromDeg, toDeg) {
        return ((toDeg - fromDeg) % 360.0 + 540.0) % 360.0 - 180.0
    }

    function tickSector(i) {
        var deg = (i * 360.0) / tickCount
        var wrapped = (deg + 15.0) % 360.0
        return Math.floor(wrapped / 30.0) % sectorsCount
    }

    function initTicks() {
        var vals = []
        var tgts = []
        var dlys = []
        for (var i = 0; i < tickCount; i++) {
            vals.push(0.0)
            tgts.push(0.0)
            dlys.push(0.0)
        }
        tickValues = vals
        tickTargets = tgts
        tickDelayMs = dlys
    }

    function syncMask(mask) {
        if (tickValues.length !== tickCount) initTicks()
        var newlyLit = mask & ~lastMask
        var cleared = ~mask & lastMask

        for (var i = 0; i < tickCount; i++) {
            var sec = tickSector(i)
            var isLit = ((mask >> sec) & 1) === 1
            if (isLit && ((newlyLit >> sec) & 1) === 1) {
                var deg = (i * 360.0) / tickCount
                var dist = Math.abs(shortestDelta(angleDeg, deg))
                tickTargets[i] = 1.0
                tickDelayMs[i] = Math.min(85, dist * 2.4)
            } else if (!isLit && ((cleared >> sec) & 1) === 1) {
                tickTargets[i] = 0.0
                tickDelayMs[i] = 0.0
            } else {
                tickTargets[i] = isLit ? 1.0 : 0.0
            }
        }
        lastMask = mask
        ringCanvas.requestPaint()
    }

    Component.onCompleted: {
        initTicks()
        syncMask(sectorsMask)
        arrowAngleDeg = targetAngleDeg
    }

    onSectorsMaskChanged: syncMask(sectorsMask)

    onStageChanged: {
        if (stage === "complete") {
            checkmarkProgress = 0.0
            checkmarkDelayTimer.restart()
        } else {
            checkmarkDelayTimer.stop()
            checkmarkProgress = 0.0
        }
        ringCanvas.requestPaint()
    }

    FrameAnimation {
        running: root.visible
        onTriggered: {
            var now = Date.now()
            var dt = root.lastFrameMs > 0 ? Math.min(50, now - root.lastFrameMs) : 16
            root.lastFrameMs = now
            root.breathPhase = (root.breathPhase + dt * 0.0032) % (Math.PI * 2)

            var dirty = false

            // Smoothly orbit the Pixel directional triangle toward targetAngleDeg.
            if (root.targetSector >= 0) {
                var delta = root.shortestDelta(root.arrowAngleDeg, root.targetAngleDeg)
                if (Math.abs(delta) > 0.25) {
                    root.arrowAngleDeg = (root.arrowAngleDeg + delta * Math.min(1.0, dt / 95.0) + 360.0) % 360.0
                    dirty = true
                }
            }

            if (root.tickValues.length === root.tickCount) {
                var speed = dt / 120.0
                for (var i = 0; i < root.tickCount; i++) {
                    if (root.tickDelayMs[i] > 0) {
                        root.tickDelayMs[i] = Math.max(0, root.tickDelayMs[i] - dt)
                        dirty = true
                        continue
                    }
                    var cur = root.tickValues[i]
                    var tgt = root.tickTargets[i]
                    if (Math.abs(tgt - cur) > 0.003) {
                        var next = cur + (tgt - cur) * Math.min(1.0, speed * 1.4)
                        if (Math.abs(tgt - next) < 0.004) next = tgt
                        root.tickValues[i] = next
                        dirty = true
                    }
                }
            }

            if (dirty || root.stage === "connecting" || root.stage === "positioning"
                || root.stage === "scanning" || root.completionProgress > 0.0) {
                ringCanvas.requestPaint()
            }
        }
    }

    // Circular mirrored live camera disc.
    CircularVideoItem {
        id: videoDisc
        width: root.discDiameter
        height: root.discDiameter
        anchors.centerIn: parent
        frame: root.frameImage
        veilOpacity: (root.stage === "complete") ? 0.52 : 0.0

        Behavior on veilOpacity {
            NumberAnimation { duration: 360; easing.type: Easing.InOutCubic }
        }
    }

    Canvas {
        id: ringCanvas
        anchors.fill: parent
        renderStrategy: Canvas.Cooperative

        function rgbaStr(c, alpha) {
            return "rgba("
                + Math.round(c.r * 255) + ","
                + Math.round(c.g * 255) + ","
                + Math.round(c.b * 255) + ","
                + Math.max(0, Math.min(1, alpha)).toFixed(3) + ")"
        }

        onPaint: {
            var ctx = getContext("2d")
            ctx.reset()
            var cx = width / 2
            var cy = height / 2

            // 1. Clean subtle Pixel base track ring around the camera disc.
            var baseAlpha = (root.stage === "connecting")
                ? (0.28 + 0.22 * Math.sin(root.breathPhase))
                : (0.45 * (1.0 - root.completionProgress))
            if (baseAlpha > 0.01) {
                ctx.save()
                ctx.strokeStyle = rgbaStr(root.faceDetected && root.stage === "positioning" ? root.accentColor : root.trackColor,
                                          root.faceDetected && root.stage === "positioning" ? 0.85 : baseAlpha)
                ctx.lineWidth = root.stage === "positioning" ? 3.0 : 2.0
                ctx.beginPath()
                ctx.arc(cx, cy, root.trackRadius, 0, Math.PI * 2)
                ctx.stroke()
                ctx.restore()
            }

            // 2. Dense Pixel-style radial hatch ticks for captured arcs + subtle live gaze highlight.
            var tickMaster = (1.0 - root.completionProgress)
            if (tickMaster > 0.01 && root.stage === "scanning" && root.tickValues.length === root.tickCount) {
                ctx.save()
                ctx.lineCap = "butt"

                var showGaze = root.faceDetected && root.radius >= 0.25

                for (var i = 0; i < root.tickCount; i++) {
                    var deg = (i * 360.0) / root.tickCount
                    var rad = (deg - 90.0) * Math.PI / 180.0
                    var cosA = Math.cos(rad)
                    var sinA = Math.sin(rad)

                    var fill = root.tickValues[i]
                    var gazeBoost = 0.0
                    if (showGaze && fill < 0.5) {
                        var angDist = Math.abs(root.shortestDelta(root.angleDeg, deg))
                        if (angDist < 22.0) {
                            gazeBoost = (1.0 - angDist / 22.0) * Math.min(1.0, root.radius / 0.7)
                        }
                    }

                    if (fill < 0.01 && gazeBoost < 0.05) continue

                    var halfLen = (root.tickOuterRadius - root.tickInnerRadius) * 0.5
                    var midR = (root.tickInnerRadius + root.tickOuterRadius) * 0.5
                    var curHalf = fill > 0.01
                        ? halfLen * (0.35 + 0.65 * fill)
                        : halfLen * 0.55 * gazeBoost

                    ctx.strokeStyle = fill > 0.01
                        ? rgbaStr(root.accentColor, (0.25 + 0.75 * fill) * tickMaster)
                        : rgbaStr(root.accentBright, 0.45 * gazeBoost * tickMaster)
                    ctx.lineWidth = fill > 0.01 ? 2.0 : 1.6

                    ctx.beginPath()
                    ctx.moveTo(cx + cosA * (midR - curHalf), cy + sinA * (midR - curHalf))
                    ctx.lineTo(cx + cosA * (midR + curHalf), cy + sinA * (midR + curHalf))
                    ctx.stroke()
                }
                ctx.restore()
            }

            // 3. Signature Pixel orbiting directional triangle pointer outside the ring.
            if (root.arrowAlpha > 0.01 && root.completionProgress < 0.8) {
                var aRad = (root.arrowAngleDeg - 90.0) * Math.PI / 180.0
                var bob = 2.0 * Math.sin(root.breathPhase * 1.6)
                var dist = root.arrowRadius + bob

                ctx.save()
                ctx.translate(cx + Math.cos(aRad) * dist, cy + Math.sin(aRad) * dist)
                ctx.rotate(aRad + Math.PI / 2)
                ctx.fillStyle = rgbaStr(root.accentBright, root.arrowAlpha * (1.0 - root.completionProgress))
                ctx.beginPath()
                ctx.moveTo(0, -6.5)     // outward tip
                ctx.lineTo(6.5, 4.5)    // base right
                ctx.lineTo(-6.5, 4.5)   // base left
                ctx.closePath()
                ctx.fill()
                ctx.restore()
            }

            // 4. Completion solid accent ring + crisp checkmark.
            if (root.completionProgress > 0.01) {
                var cp = root.completionProgress
                var solidR = root.trackRadius

                ctx.save()
                ctx.strokeStyle = rgbaStr(root.accentColor, 0.22 * cp)
                ctx.lineWidth = 12.0
                ctx.beginPath()
                ctx.arc(cx, cy, solidR, 0, Math.PI * 2)
                ctx.stroke()

                ctx.strokeStyle = rgbaStr(root.accentColor, 0.98 * cp)
                ctx.lineWidth = 5.0
                ctx.beginPath()
                ctx.arc(cx, cy, solidR, 0, Math.PI * 2)
                ctx.stroke()
                ctx.restore()

                if (root.checkmarkProgress > 0.01) {
                    var ck = root.checkmarkProgress
                    var p0x = cx - 26, p0y = cy + 2
                    var p1x = cx - 7,  p1y = cy + 21
                    var p2x = cx + 29, p2y = cy - 17

                    var seg1 = Math.min(1.0, ck / 0.42)
                    var seg2 = ck > 0.42 ? (ck - 0.42) / 0.58 : 0.0

                    ctx.save()
                    ctx.strokeStyle = rgbaStr(root.accentBright, 1.0)
                    ctx.lineWidth = 6.5
                    ctx.lineCap = "round"
                    ctx.lineJoin = "round"
                    ctx.beginPath()
                    ctx.moveTo(p0x, p0y)
                    ctx.lineTo(p0x + (p1x - p0x) * seg1, p0y + (p1y - p0y) * seg1)
                    if (seg2 > 0.0) {
                        ctx.lineTo(p1x + (p2x - p1x) * seg2, p1y + (p2y - p1y) * seg2)
                    }
                    ctx.stroke()
                    ctx.restore()
                }
            }
        }
    }
}
