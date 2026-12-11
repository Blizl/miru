import QtQuick
import QtQuick.Window

Window {
  id: win

  width: 256
  height: 56
  x: Math.round((Screen.width - width) / 2)
  y: 28
  color: "transparent"
  flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.Tool | Qt.WindowDoesNotAcceptFocus
  visible: pillOpacity > 0.01

  property string stateUrl: {
    var args = Qt.application.arguments || []
    for (var i = 0; i < args.length; i++) {
      if (String(args[i]).indexOf("file://") === 0) return String(args[i])
    }
    return ""
  }

  property string scanState: "idle"
  property string scanDetail: ""
  property string displayState: "idle"
  property string lastRawJson: ""
  property real pillOpacity: displayState !== "idle" ? 1.0 : 0.0
  property real spinPhase: 0.0

  Behavior on pillOpacity {
    NumberAnimation { duration: 160; easing.type: Easing.OutCubic }
  }

  function applyEvent(obj) {
    if (!obj || obj.event !== "state") return
    var nextState = String(obj.state || "idle")
    var nextDetail = obj.detail ? String(obj.detail) : ""
    scanState = nextState
    scanDetail = nextDetail

    if (nextState === "scanning") {
      holdTimer.stop()
      displayState = "scanning"
    } else if (nextState === "unlocked" || nextState === "failed") {
      displayState = nextState
      holdTimer.restart()
    } else {
      if (!holdTimer.running) {
        displayState = "idle"
      }
    }
    ringCanvas.requestPaint()
  }

  function statusText() {
    if (displayState === "unlocked") return "Face unlocked"
    if (displayState === "failed") return "Not recognized"
    if (scanDetail === "eyes_closed") return "Open your eyes"
    if (scanDetail === "look_at_screen") return "Look at the camera"
    return "Verifying face…"
  }

  function accentColor() {
    if (displayState === "unlocked") return "#34d399"
    if (displayState === "failed") return "#f87171"
    if (scanDetail === "eyes_closed" || scanDetail === "look_at_screen") return "#fbbf24"
    return "#38bdf8"
  }

  Timer {
    id: holdTimer
    interval: 850
    repeat: false
    onTriggered: {
      if (win.scanState !== "scanning") {
        win.displayState = "idle"
      }
    }
  }

  NumberAnimation {
    target: win
    property: "spinPhase"
    from: 0.0
    to: 1.0
    duration: 1200
    loops: Animation.Infinite
    running: win.displayState === "scanning"
  }

  onSpinPhaseChanged: ringCanvas.requestPaint()
  onDisplayStateChanged: ringCanvas.requestPaint()

  Timer {
    id: pollTimer
    interval: 100
    repeat: true
    running: win.stateUrl.length > 0
    onTriggered: {
      var xhr = new XMLHttpRequest()
      xhr.open("GET", win.stateUrl)
      xhr.onreadystatechange = function() {
        if (xhr.readyState === XMLHttpRequest.DONE && (xhr.status === 200 || xhr.status === 0)) {
          var raw = String(xhr.responseText || "").trim()
          if (raw.length > 0 && raw !== win.lastRawJson) {
            win.lastRawJson = raw
            try {
              var parsed = JSON.parse(raw)
              win.applyEvent(parsed)
            } catch (e) {}
          }
        }
      }
      xhr.send()
    }
  }

  Rectangle {
    id: pill
    anchors.centerIn: parent
    width: Math.max(190, contentRow.implicitWidth + 32)
    height: 44
    radius: height / 2
    color: Qt.rgba(0.08, 0.09, 0.12, 0.88)
    border.width: 1
    border.color: Qt.rgba(1, 1, 1, 0.14)
    opacity: win.pillOpacity

    Row {
      id: contentRow
      anchors.centerIn: parent
      spacing: 10

      Canvas {
        id: ringCanvas
        width: 20
        height: 20
        anchors.verticalCenter: parent.verticalCenter
        antialiasing: true

        onPaint: {
          var ctx = getContext("2d")
          ctx.clearRect(0, 0, width, height)
          var cx = width / 2
          var cy = height / 2
          var r = 7.5
          var col = win.accentColor()

          ctx.beginPath()
          ctx.arc(cx, cy, r, 0, Math.PI * 2, false)
          ctx.strokeStyle = Qt.rgba(1, 1, 1, 0.18)
          ctx.lineWidth = 2.0
          ctx.stroke()

          if (win.displayState === "scanning") {
            var a0 = -Math.PI / 2 + win.spinPhase * Math.PI * 2
            ctx.beginPath()
            ctx.arc(cx, cy, r, a0, a0 + Math.PI * 0.85, false)
            ctx.strokeStyle = col
            ctx.lineWidth = 2.4
            ctx.lineCap = "round"
            ctx.stroke()
          } else if (win.displayState === "unlocked" || win.displayState === "failed") {
            ctx.beginPath()
            ctx.arc(cx, cy, r, 0, Math.PI * 2, false)
            ctx.strokeStyle = col
            ctx.lineWidth = 2.4
            ctx.stroke()
          }
        }
      }

      Text {
        anchors.verticalCenter: parent.verticalCenter
        text: win.statusText()
        color: "#f8fafc"
        font.pixelSize: 13
        font.weight: Font.Medium
      }
    }
  }
}
