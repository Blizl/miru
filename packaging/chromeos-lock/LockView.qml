import QtQuick
import QtQuick.Effects
import Quickshell
import Quickshell.Io
import Quickshell.Services.Mpris
import Quickshell.Services.UPower
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "WeatherModel.js" as WeatherModel
import "FaceUnlockModel.js" as FaceUnlockModel

// ChromeOS-style lock.
// Ambient: sharp wallpaper, big clock + weather bottom-left, now playing
// top-right, shut down + battery bottom-right.
// Active (mouse/keyboard, or only Enter/click/typing with activateOnAnyInput off):
// wallpaper blurs, avatar + pill password field fade in;
// back to ambient after a stretch with no activity and an empty field.
Item {
  id: root

  property string backgroundPath: ""
  property string videoPosterPath: ""
  property int backgroundVersion: 0
  property string userName: ""
  property bool fingerprintConfigured: false
  property bool fingerprintUnavailable: false
  property bool authenticatingPassword: false
  property string faceState: "hidden"
  property string faceDetail: ""
  property bool faceScanStarting: false
  property bool faceUnlockAvailable: false
  property bool facePasswordPrompt: false
  property string faceDropStyle: "subtle"
  property string faceStyle: "avatar"
  property var flashChallenge: null
  property bool awaitingFrameAck: false
  property string failureMessage: ""
  property int failedAttempts: 0
  property bool inputEnabled: true
  property bool loadBackground: true
  property string passwordText: ""
  property bool syncingPasswordText: false
  // Fetches current conditions from Open-Meteo every 15 minutes and on lock.
  // Turned off with "weather": false on the plugin's entry in shell.json.
  property bool weatherEnabled: true
  // false: pointer movement and keys other than Enter only wake the display;
  // the password view waits for Enter, a click, or typing. Suits laptops,
  // where opening the lid usually brushes the touchpad.
  property bool activateOnAnyInput: true

  Commons.Translations { id: strings; directory: Qt.resolvedUrl("i18n") }

  readonly property string placeholderText: Commons.I18n.t("lock.enterPassword")
  readonly property string displayName: userName && userName.length > 0
    ? userName.charAt(0).toUpperCase() + userName.slice(1)
    : "User"
  readonly property string homeDir: Quickshell.env("HOME") || ""
  readonly property string facePath: homeDir + "/.face"
  readonly property var uiLocale: Qt.locale(Commons.I18n.formatLocale)

  readonly property int avatarSize: 160
  readonly property int avatarCenterOffsetY: -104
  // Face-unlock drop-in choreography ("subtle" vs "top").
  readonly property real faceDropStartScale: faceDropStyle === "top" ? 0.40 : 0.62
  readonly property real faceDropTravelRatio: faceDropStyle === "top" ? 0.32 : 0.14
  readonly property real faceDropMaxPx: faceDropStyle === "top" ? 280 : 120
  readonly property int faceDropDurationMs: faceDropStyle === "top" ? 620 : 500
  readonly property int fieldWidth: 300
  readonly property int fieldHeight: 46
  readonly property int fieldFontSize: 15
  readonly property int passwordDotFontSize: 15
  readonly property int passwordDotLetterSpacing: 3
  readonly property int shelfHeight: 40
  readonly property int edgeMargin: 28
  readonly property int idleTimeoutMs: 20000
  readonly property color glass: Qt.rgba(1, 1, 1, 0.16)
  readonly property color glassHover: Qt.rgba(1, 1, 1, 0.26)
  readonly property color glassText: "#ffffff"
  readonly property color glassTextDim: Qt.rgba(1, 1, 1, 0.75)
  readonly property color errorColor: Commons.Color.lock.textError

  readonly property real fingerprintReserve: fingerprintConfigured ? Math.round(fingerprintIcon.implicitWidth + 10) : 0
  readonly property real passwordDotScale: dotMetrics.advanceWidth > 0
    ? Math.min(1, (passwordInput.width - 4) / dotMetrics.advanceWidth)
    : 1
  readonly property bool faceEvaluating: faceState === "scanning" || faceState === "success"
  readonly property bool faceVisible: faceState !== "hidden"
  readonly property bool checkingPassword: authenticatingPassword && !faceEvaluating && !faceScanStarting
  readonly property bool showPasswordCursor: inputEnabled && !checkingPassword && failureMessage.length === 0
  readonly property bool errorState: failureMessage.length > 0

  // Active (password) mode vs ambient mode.
  property bool recentActivity: false
  // Ignore input for a moment after locking (the lock shortcut's own keys,
  // the synthetic pointer event when the surface appears under the cursor).
  property bool activityArmed: false
  property real pointerStartX: NaN
  property real pointerStartY: NaN
  readonly property bool faceTopMinimal: faceStyle === "top"
  readonly property bool showCredentials: (recentActivity || passwordText.length > 0 || errorState || faceState === "failure" || checkingPassword)
    && (!(faceEvaluating || faceScanStarting) || passwordText.length > 0 || errorState)
  readonly property bool podShown: showCredentials || (!faceTopMinimal && faceVisible)

  readonly property bool video: Util.isVideoPath(root.backgroundPath)

  // ---- Battery ----
  readonly property int batteryPercent: {
    var d = UPower.displayDevice
    if (!d || !d.isPresent) return -1
    return Math.round(Number(d.percentage || 0) * 100)
  }
  readonly property bool charging: UPower.displayDevice && UPower.displayDevice.state === UPowerDeviceState.Charging

  // ---- Now playing ----
  readonly property var activePlayer: {
    var list = Mpris.players.values
    for (var i = 0; i < list.length; i++) {
      var p = list[i]
      if (p && p.trackTitle && p.playbackState === MprisPlaybackState.Playing) return p
    }
    return null
  }
  readonly property string nowPlaying: {
    if (!activePlayer) return ""
    var title = String(activePlayer.trackTitle || "").slice(0, 120)
    var artist = String(activePlayer.trackArtist || "").slice(0, 120)
    return artist.length > 0 ? title + "  •  " + artist : title
  }

  // ---- Weather (same Open-Meteo source and location as Omarchy's weather widget) ----
  property var weatherLocation: ({ name: "", latitude: null, longitude: null })
  property string weatherTemp: ""
  property string weatherIcon: ""
  readonly property bool useImperial: WeatherModel.shouldUseImperial("", Qt.locale().name, "")

  signal submitPassword(string password)
  signal faceScanRequested()
  signal passwordTextEdited(string password)
  signal clearFailureRequested()
  signal wakeRequested()
  signal flashStepRendered(int challengeId, int stepIdx)
  signal framePresented()

  function resetAmbient() {
    recentActivity = false
    activityArmed = false
    pointerStartX = NaN
    pointerStartY = NaN
    armTimer.restart()
  }

  function pointerMoved(x, y) {
    root.wakeRequested()
    if (isNaN(pointerStartX)) {
      pointerStartX = x
      pointerStartY = y
      return
    }
    // With activateOnAnyInput off, movement only keeps an open view open.
    if ((activateOnAnyInput || podShown)
        && Math.abs(x - pointerStartX) + Math.abs(y - pointerStartY) > 6) noteActivity()
  }

  function noteActivity() {
    if (!activityArmed) {
      root.wakeRequested()
      return
    }
    recentActivity = true
    idleTimer.restart()
    root.wakeRequested()
  }

  function forcePasswordFocus() {
    passwordInput.forceActiveFocus()
  }

  function clearPassword() {
    passwordTextEdited("")
  }

  function submitCurrent() {
    var submitted = root.passwordText
    root.passwordTextEdited("")
    if (submitted.length > 0 || root.faceUnlockAvailable) root.submitPassword(submitted)
  }

  function dropsAutoRepeat(key) {
    return key !== Qt.Key_Backspace && key !== Qt.Key_Delete
  }

  // Keypad keys seen with Num Lock off, mapped to the digit printed on them.
  function keypadDigit(event) {
    if (!(event.modifiers & Qt.KeypadModifier)) return ""
    switch (event.key) {
      case Qt.Key_Insert: return "0"
      case Qt.Key_End: return "1"
      case Qt.Key_Down: return "2"
      case Qt.Key_PageDown: return "3"
      case Qt.Key_Left: return "4"
      case Qt.Key_Clear: return "5"
      case Qt.Key_Right: return "6"
      case Qt.Key_Home: return "7"
      case Qt.Key_Up: return "8"
      case Qt.Key_PageUp: return "9"
    }
    return ""
  }

  function syncPasswordText() {
    if (passwordInput.text === passwordText) return
    syncingPasswordText = true
    passwordInput.text = passwordText
    syncingPasswordText = false
  }

  function restorePasswordFocus() {
    if (inputEnabled && passwordInput.enabled && !passwordInput.activeFocus) forcePasswordFocus()
  }

  function batteryIcon() {
    if (charging) return "󰂄"
    var p = batteryPercent
    if (p >= 95) return "󰁹"
    if (p >= 80) return "󰂂"
    if (p >= 60) return "󰂀"
    if (p >= 40) return "󰁾"
    if (p >= 20) return "󰁼"
    return "󰁺"
  }

  // weather.json is read only when a fetch is due, and at most 4 KiB of it:
  // a larger file is ignored.
  readonly property int weatherLocationMaxBytes: 4096

  function refreshWeather() {
    if (!weatherEnabled || locationProc.running || weatherProc.running) return
    locationProc.running = true
  }

  function applyWeatherLocation(raw) {
    var text = String(raw || "")
    weatherLocation = text.length > weatherLocationMaxBytes
      ? WeatherModel.parseLocationFile("")
      : WeatherModel.parseLocationFile(text)
    fetchWeather()
  }

  function fetchWeather() {
    var lat = parseFloat(String(weatherLocation.latitude))
    var lon = parseFloat(String(weatherLocation.longitude))
    if (!weatherEnabled || isNaN(lat) || isNaN(lon) || weatherProc.running) return
    weatherProc.command = ["curl", "-fsS", "--max-time", "5", "--max-filesize", "65536",
      "https://api.open-meteo.com/v1/forecast"
      + "?latitude=" + encodeURIComponent(String(lat))
      + "&longitude=" + encodeURIComponent(String(lon))
      + "&current=temperature_2m,weather_code,is_day&timezone=auto"]
    weatherProc.running = true
  }

  function applyWeather(raw) {
    if (!weatherEnabled) return
    if (!raw || raw.length > 65536) return
    var data
    try { data = JSON.parse(raw) } catch (e) { return }
    var current = WeatherModel.openMeteoCurrentCondition(data)
    if (!current) return
    var value = root.useImperial ? current.temp_F : current.temp_C
    if (String(value).length > 4) return
    weatherTemp = WeatherModel.formatTemp(value, root.useImperial)
    weatherIcon = WeatherModel.currentIcon(current, "")
  }

  onPasswordTextChanged: syncPasswordText()
  onInputEnabledChanged: {
    if (inputEnabled) Qt.callLater(forcePasswordFocus)
  }
  onAuthenticatingPasswordChanged: {
    if (!authenticatingPassword && inputEnabled) Qt.callLater(forcePasswordFocus)
  }
  onPodShownChanged: {
    if (podShown && inputEnabled) Qt.callLater(forcePasswordFocus)
  }
  onFaceStateChanged: {
    if (faceState !== "scanning" && inputEnabled) Qt.callLater(forcePasswordFocus)
  }
  onLoadBackgroundChanged: {
    if (loadBackground) {
      resetAmbient()
      refreshWeather()
    }
  }

  onFlashChallengeChanged: flashOverlay.applyChallenge(flashChallenge)
  onWeatherEnabledChanged: {
    if (!weatherEnabled) {
      weatherTemp = ""
      weatherIcon = ""
    } else if (loadBackground) {
      refreshWeather()
    }
  }

  Window.onActiveFocusItemChanged: Qt.callLater(restorePasswordFocus)
  // Fallback if focus ever lands on root instead of passwordInput (e.g. after
  // a display wake or compositor focus handoff): wake the screen and restore focus.
  Keys.onPressed: function(event) {
    root.wakeRequested()
    if (root.inputEnabled) root.forcePasswordFocus()
    if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter) {
      if (root.faceTopMinimal && !root.showCredentials && root.faceUnlockAvailable && root.passwordText.length === 0) {
        root.wakeRequested()
        root.submitCurrent()
      } else {
        root.noteActivity()
        root.submitCurrent()
      }
      event.accepted = true
    } else if (root.activateOnAnyInput) {
      root.noteActivity()
    }
  }
  Component.onCompleted: {
    resetAmbient()
    syncPasswordText()
    // The lock view is created already locked, so loadBackground starts true
    // and never changes: fetch here as well.
    if (loadBackground) refreshWeather()
    if (inputEnabled) Qt.callLater(forcePasswordFocus)
  }

  Timer {
    id: armTimer
    interval: 800
    onTriggered: root.activityArmed = true
  }

  Timer {
    id: idleTimer
    interval: root.idleTimeoutMs
    onTriggered: {
      root.recentActivity = false
      root.pointerStartX = NaN
      root.pointerStartY = NaN
    }
  }

  Timer {
    interval: 15 * 60 * 1000
    repeat: true
    running: root.loadBackground && root.weatherEnabled
    onTriggered: root.refreshWeather()
  }

  Process {
    id: locationProc
    command: ["/usr/bin/head", "-c", String(root.weatherLocationMaxBytes + 1),
      root.homeDir + "/.local/state/omarchy/settings/weather.json"]
    stdout: StdioCollector {
      onStreamFinished: root.applyWeatherLocation(text)
    }
  }

  Process {
    id: weatherProc
    stdout: StdioCollector {
      onStreamFinished: root.applyWeather(text)
    }
  }

  TextMetrics {
    id: dotMetrics
    font.family: Style.font.family
    font.pixelSize: root.passwordDotFontSize
    font.letterSpacing: root.passwordDotLetterSpacing
    text: "●".repeat(passwordInput.text.length)
  }

  SystemClock {
    id: clock
    precision: SystemClock.Minutes
  }

  Process {
    id: powerOff
    command: ["systemctl", "poweroff"]
  }

  Rectangle {
    anchors.fill: parent
    color: Commons.Color.background

    BackgroundMedia {
      id: wallpaper
      objectName: "lockWallpaper"
      anchors.fill: parent
      path: root.loadBackground ? (root.video ? root.videoPosterPath : root.backgroundPath) : ""
      version: root.backgroundVersion
      cached: true
      constrainDecode: true
      decodeSize: Qt.size(width, height)
    }

    // Blur + dim only while the password pod is up.
    MultiEffect {
      anchors.fill: wallpaper
      source: wallpaper
      autoPaddingEnabled: false
      blurEnabled: root.loadBackground && wallpaper.ready
      blurMax: 64
      blur: root.podShown ? 0.55 : 0.0
      brightness: root.podShown ? -0.12 : 0.0
      Behavior on blur { NumberAnimation { duration: Style.duration(360); easing.type: Easing.OutCubic } }
      Behavior on brightness { NumberAnimation { duration: Style.duration(360); easing.type: Easing.OutCubic } }
    }

    Rectangle {
      anchors.fill: parent
      color: "black"
      opacity: root.podShown ? 0.28 : 0.0
      Behavior on opacity { NumberAnimation { duration: Style.duration(360); easing.type: Easing.OutCubic } }
    }

    // Soft scrims keep the corner text readable on bright wallpapers.
    Rectangle {
      anchors.left: parent.left
      anchors.right: parent.right
      anchors.bottom: parent.bottom
      height: parent.height * 0.4
      gradient: Gradient {
        GradientStop { position: 0.0; color: Qt.rgba(0, 0, 0, 0) }
        GradientStop { position: 1.0; color: Qt.rgba(0, 0, 0, 0.45) }
      }
    }

    Rectangle {
      anchors.left: parent.left
      anchors.right: parent.right
      anchors.top: parent.top
      height: 120
      visible: root.nowPlaying.length > 0
      gradient: Gradient {
        GradientStop { position: 0.0; color: Qt.rgba(0, 0, 0, 0.3) }
        GradientStop { position: 1.0; color: Qt.rgba(0, 0, 0, 0) }
      }
    }

    MouseArea {
      anchors.fill: parent
      hoverEnabled: true
      onClicked: { root.noteActivity(); root.forcePasswordFocus() }
      onPositionChanged: function(mouse) { root.pointerMoved(mouse.x, mouse.y) }
    }

    // ---- Top-right: now playing ----
    Row {
      anchors.top: parent.top
      anchors.right: parent.right
      anchors.topMargin: root.edgeMargin
      anchors.rightMargin: root.edgeMargin
      spacing: 10
      visible: root.nowPlaying.length > 0

      Text {
        textFormat: Text.PlainText
        anchors.verticalCenter: parent.verticalCenter
        text: "󰝚"
        color: root.glassText
        font.family: Style.font.family
        font.pixelSize: 16
      }

      Text {
        textFormat: Text.PlainText
        anchors.verticalCenter: parent.verticalCenter
        width: Math.min(implicitWidth, 520)
        elide: Text.ElideRight
        text: root.nowPlaying
        color: root.glassText
        font.family: Style.font.family
        font.pixelSize: 15
      }
    }

    // ---- Bottom-left: clock, weather, date ----
    Column {
      anchors.left: parent.left
      anchors.bottom: parent.bottom
      anchors.leftMargin: root.edgeMargin + 8
      anchors.bottomMargin: root.edgeMargin
      spacing: 4

      Row {
        spacing: 26

        Text {
          id: bigClock
          textFormat: Text.PlainText
          text: root.uiLocale.toString(clock.date, "HH:mm")
          color: root.glassText
          font.family: Style.font.family
          font.pixelSize: 76
          font.weight: Font.Normal
        }

        Row {
          anchors.verticalCenter: bigClock.verticalCenter
          spacing: 10
          visible: root.weatherTemp.length > 0

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: root.weatherIcon
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 34
          }

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: root.weatherTemp
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 34
          }
        }
      }

      Text {
        textFormat: Text.PlainText
        leftPadding: 4
        text: {
          var d = root.uiLocale.toString(clock.date, strings.t("dateFormat"))
          var place = String(root.weatherLocation.name || "").slice(0, 60)
          return place.length > 0 && root.weatherTemp.length > 0 ? d + "  •  " + place : d
        }
        color: root.glassTextDim
        font.family: Style.font.family
        font.pixelSize: 15
      }
    }

    // ---- Center: avatar, name, password (active mode / face unlock) ----
    // Keep visible: true even at opacity 0 so passwordInput never loses Qt
    // activeFocus in ambient mode or after display blanking (opacity 0 skips
    // rendering while keeping keyboard wake/input alive).
    Item {
      id: userPod
      anchors.fill: parent
      opacity: root.podShown ? 1 : 0
      scale: root.podShown ? 1 : 0.97
      Behavior on opacity { NumberAnimation { duration: Style.duration(root.podShown ? 110 : 160); easing.type: Easing.OutCubic } }
      Behavior on scale { NumberAnimation { duration: Style.duration(180); easing.type: Easing.Bezier; easing.bezierCurve: Style.easeOut } }

      Item {
        id: avatarContainer
        anchors.centerIn: parent
        anchors.verticalCenterOffset: root.avatarCenterOffsetY
        width: root.avatarSize
        height: root.avatarSize
        z: 2

        property real dropOffsetY: 0
        property real dropScale: 1.0

        readonly property real dropDistance: root.height > 0
          ? Math.round(Math.min(root.height * root.faceDropTravelRatio, root.faceDropMaxPx))
          : root.faceDropMaxPx

        transform: [
          Translate { y: avatarContainer.dropOffsetY },
          Scale {
            origin.x: avatarContainer.width / 2
            origin.y: avatarContainer.height / 2
            xScale: avatarContainer.dropScale
            yScale: avatarContainer.dropScale
          }
        ]

        function triggerDropIn() {
          dropInAnimation.stop()
          dropResetAnimation.stop()
          dropOffsetY = -dropDistance
          dropScale = root.faceDropStartScale
          dropInAnimation.restart()
        }

        function settleCentered() {
          dropInAnimation.stop()
          if (dropOffsetY !== 0 || dropScale !== 1.0) {
            dropResetAnimation.restart()
          }
        }

        // Hold briefly at the start position while userPod fades in so the
        // smaller avatar registers first, then glide smoothly down and enlarge.
        SequentialAnimation {
          id: dropInAnimation

          PauseAnimation { duration: Style.duration(80) }

          ParallelAnimation {
            NumberAnimation {
              target: avatarContainer
              property: "dropOffsetY"
              to: 0
              duration: Style.duration(root.faceDropDurationMs)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: avatarContainer
              property: "dropScale"
              to: 1.0
              duration: Style.duration(root.faceDropDurationMs)
              easing.type: Easing.OutCubic
            }
          }
        }

        ParallelAnimation {
          id: dropResetAnimation

          NumberAnimation {
            target: avatarContainer
            property: "dropOffsetY"
            to: 0
            duration: Style.duration(240)
            easing.type: Easing.OutCubic
          }
          NumberAnimation {
            target: avatarContainer
            property: "dropScale"
            to: 1.0
            duration: Style.duration(240)
            easing.type: Easing.OutCubic
          }
        }

        Connections {
          target: root
          function onFaceStateChanged() {
            if (root.faceState === "scanning") {
              if (credentialsBlock.opacity < 0.25) avatarContainer.triggerDropIn()
              else avatarContainer.settleCentered()
            } else if (root.faceState === "hidden") {
              avatarContainer.settleCentered()
            }
          }
          function onPodShownChanged() {
            if (!root.podShown) avatarContainer.settleCentered()
          }
          function onLoadBackgroundChanged() {
            if (root.loadBackground && root.faceState === "scanning") {
              avatarContainer.triggerDropIn()
            }
          }
        }

        Component.onCompleted: {
          if (root.loadBackground && root.faceState === "scanning") {
            triggerDropIn()
          }
        }

        Rectangle {
          anchors.fill: parent
          radius: width / 2
          color: Commons.Color.accent
          visible: faceImage.status !== Image.Ready

          Text {
            textFormat: Text.PlainText
            anchors.centerIn: parent
            text: root.displayName.length > 0 ? root.displayName.charAt(0) : "?"
            color: "#ffffff"
            font.family: Style.font.family
            font.pixelSize: Math.round(root.avatarSize * 0.44)
            font.weight: Font.Medium
          }
        }

        Image {
          id: faceImage
          anchors.fill: parent
          source: "file://" + root.facePath
          sourceSize: Qt.size(root.avatarSize * 2, root.avatarSize * 2)
          fillMode: Image.PreserveAspectCrop
          cache: false
          visible: false
        }

        Rectangle {
          id: avatarMask
          anchors.fill: parent
          radius: width / 2
          visible: false
          layer.enabled: true
        }

        MultiEffect {
          anchors.fill: parent
          source: faceImage
          visible: faceImage.status === Image.Ready
          maskEnabled: true
          maskSource: avatarMask
          maskThresholdMin: 0.5
          maskSpreadAtMin: 1.0
        }

        // White outline ring over the circular face avatar:
        // thin white outline at rest, a soft tapered white light shimmer
        // gliding smoothly around the rim while evaluating, and a crisp
        // solid white snap + expanding ripple on validation.
        Item {
          id: faceRing
          anchors.fill: parent
          anchors.margins: -28
          visible: root.faceUnlockAvailable || root.faceState !== "hidden"

          property real shimmerPhase: 0.0
          property real shimmerAlpha: 0.0
          property real solidAlpha: 0.0
          property real haloAlpha: 0.0
          property real rippleProgress: 0.0
          property real rippleAlpha: 0.0
          property real baseAlpha: root.faceState === "success" ? 0.0 : (root.faceState === "scanning" ? 0.34 : 0.40)
          property color ringColor: "#ffffff"

          Behavior on baseAlpha {
            NumberAnimation { duration: Style.duration(200); easing.type: Easing.OutCubic }
          }

          onShimmerPhaseChanged: ringCanvas.requestPaint()
          onShimmerAlphaChanged: ringCanvas.requestPaint()
          onSolidAlphaChanged: ringCanvas.requestPaint()
          onHaloAlphaChanged: ringCanvas.requestPaint()
          onRippleProgressChanged: ringCanvas.requestPaint()
          onRippleAlphaChanged: ringCanvas.requestPaint()
          onBaseAlphaChanged: ringCanvas.requestPaint()
          onRingColorChanged: ringCanvas.requestPaint()

          function syncState() {
            shimmerOrbitAnimation.stop()
            shimmerFadeInAnimation.stop()
            successAnimation.stop()
            failureAnimation.stop()
            hideAnimation.stop()

            if (root.faceState === "scanning") {
              ringColor = "#ffffff"
              shimmerPhase = 0.0
              solidAlpha = 0.0
              haloAlpha = 0.0
              rippleProgress = 0.0
              rippleAlpha = 0.0
              shimmerFadeInAnimation.restart()
              shimmerOrbitAnimation.restart()
            } else if (root.faceState === "success") {
              ringColor = "#ffffff"
              rippleProgress = 0.0
              rippleAlpha = 0.0
              successAnimation.restart()
            } else if (root.faceState === "failure") {
              rippleAlpha = 0.0
              failureAnimation.restart()
            } else {
              hideAnimation.restart()
            }
            ringCanvas.requestPaint()
          }

          Connections {
            target: root
            function onFaceStateChanged() { faceRing.syncState() }
          }

          Component.onCompleted: syncState()

          NumberAnimation {
            id: shimmerFadeInAnimation
            target: faceRing
            property: "shimmerAlpha"
            to: 1.0
            duration: Style.duration(220)
            easing.type: Easing.OutCubic
          }

          NumberAnimation {
            id: shimmerOrbitAnimation
            target: faceRing
            property: "shimmerPhase"
            from: 0.0
            to: 1.0
            duration: Style.duration(1450)
            loops: Animation.Infinite
            easing.type: Easing.Linear
          }

          ParallelAnimation {
            id: successAnimation

            NumberAnimation {
              target: faceRing
              property: "shimmerAlpha"
              to: 0.0
              duration: Style.duration(100)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: faceRing
              property: "solidAlpha"
              to: 1.0
              duration: Style.duration(140)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: faceRing
              property: "haloAlpha"
              to: 0.36
              duration: Style.duration(160)
              easing.type: Easing.OutCubic
            }
            ColorAnimation {
              target: faceRing
              property: "ringColor"
              to: "#ffffff"
              duration: Style.duration(100)
              easing.type: Easing.OutCubic
            }

            // Soft expanding white ripple as the outline snaps solid white.
            SequentialAnimation {
              PauseAnimation { duration: Style.duration(35) }
              ParallelAnimation {
                NumberAnimation {
                  target: faceRing
                  property: "rippleProgress"
                  from: 0.0
                  to: 1.0
                  duration: Style.duration(220)
                  easing.type: Easing.OutCubic
                }
                SequentialAnimation {
                  NumberAnimation {
                    target: faceRing
                    property: "rippleAlpha"
                    from: 0.0
                    to: 0.45
                    duration: Style.duration(45)
                    easing.type: Easing.OutCubic
                  }
                  NumberAnimation {
                    target: faceRing
                    property: "rippleAlpha"
                    to: 0.0
                    duration: Style.duration(175)
                    easing.type: Easing.OutCubic
                  }
                }
              }
            }
          }

          SequentialAnimation {
            id: failureAnimation

            ParallelAnimation {
              NumberAnimation {
                target: faceRing
                property: "shimmerAlpha"
                to: 0.0
                duration: Style.duration(120)
                easing.type: Easing.OutCubic
              }
              ColorAnimation {
                target: faceRing
                property: "ringColor"
                to: root.errorColor
                duration: Style.duration(160)
                easing.type: Easing.OutCubic
              }
              NumberAnimation {
                target: faceRing
                property: "solidAlpha"
                to: 1.0
                duration: Style.duration(160)
                easing.type: Easing.OutCubic
              }
              NumberAnimation {
                target: faceRing
                property: "haloAlpha"
                to: 0.0
                duration: Style.duration(160)
                easing.type: Easing.OutCubic
              }
            }

            NumberAnimation {
              target: faceRing
              property: "solidAlpha"
              to: 0.0
              duration: Style.duration(520)
              easing.type: Easing.OutCubic
            }
          }

          ParallelAnimation {
            id: hideAnimation

            NumberAnimation {
              target: faceRing
              property: "shimmerAlpha"
              to: 0.0
              duration: Style.duration(180)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: faceRing
              property: "solidAlpha"
              to: 0.0
              duration: Style.duration(200)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: faceRing
              property: "haloAlpha"
              to: 0.0
              duration: Style.duration(200)
              easing.type: Easing.OutCubic
            }
            NumberAnimation {
              target: faceRing
              property: "rippleAlpha"
              to: 0.0
              duration: Style.duration(160)
              easing.type: Easing.OutCubic
            }
          }

          Canvas {
            id: ringCanvas
            anchors.fill: parent
            antialiasing: true
            onWidthChanged: requestPaint()
            onHeightChanged: requestPaint()
            onVisibleChanged: if (visible) requestPaint()

            onPaint: {
              var ctx = getContext("2d")
              ctx.clearRect(0, 0, width, height)
              var cx = width / 2
              var cy = height / 2
              var r = root.avatarSize / 2 + 1.5
              if (r <= 0) return

              if (faceRing.baseAlpha > 0.01) {
                ctx.beginPath()
                ctx.arc(cx, cy, r, 0, Math.PI * 2, false)
                ctx.strokeStyle = Qt.rgba(1, 1, 1, faceRing.baseAlpha)
                ctx.lineWidth = 2.0
                ctx.stroke()
              }

              if (faceRing.rippleAlpha > 0.01) {
                var rr = r + faceRing.rippleProgress * 22
                ctx.beginPath()
                ctx.arc(cx, cy, rr, 0, Math.PI * 2, false)
                ctx.strokeStyle = Qt.rgba(1, 1, 1, faceRing.rippleAlpha)
                ctx.lineWidth = Math.max(1.0, 2.6 * (1.0 - faceRing.rippleProgress * 0.6))
                ctx.stroke()
              }

              if (faceRing.shimmerAlpha > 0.01) {
                var span = Math.PI * 0.62
                var steps = 18
                var centerAngle = -Math.PI / 2 + faceRing.shimmerPhase * Math.PI * 2
                var startAngle = centerAngle - span / 2
                var stepAngle = span / steps
                ctx.lineCap = "round"

                for (var i = 0; i < steps; i++) {
                  var t = (i + 0.5) / steps
                  var weight = Math.pow(Math.sin(t * Math.PI), 1.65)
                  var a0 = startAngle + i * stepAngle
                  var a1 = a0 + stepAngle * 1.15

                  ctx.beginPath()
                  ctx.arc(cx, cy, r, a0, a1, false)
                  ctx.strokeStyle = Qt.rgba(1, 1, 1, 0.22 * weight * faceRing.shimmerAlpha)
                  ctx.lineWidth = 6.5
                  ctx.stroke()

                  ctx.beginPath()
                  ctx.arc(cx, cy, r, a0, a1, false)
                  ctx.strokeStyle = Qt.rgba(1, 1, 1, 0.92 * weight * faceRing.shimmerAlpha)
                  ctx.lineWidth = 3.0
                  ctx.stroke()
                }
              }

              if (faceRing.haloAlpha > 0.01) {
                ctx.beginPath()
                ctx.arc(cx, cy, r, 0, Math.PI * 2, false)
                ctx.strokeStyle = Qt.rgba(1, 1, 1, faceRing.haloAlpha)
                ctx.lineWidth = 6.5
                ctx.stroke()
              }

              if (faceRing.solidAlpha > 0.01) {
                ctx.beginPath()
                ctx.arc(cx, cy, r, 0, Math.PI * 2, false)
                ctx.strokeStyle = Qt.rgba(faceRing.ringColor.r, faceRing.ringColor.g, faceRing.ringColor.b, faceRing.solidAlpha)
                ctx.lineWidth = 3.5
                ctx.stroke()
              }
            }
          }
        }

        MouseArea {
          anchors.fill: parent
          enabled: root.podShown && root.inputEnabled && root.faceUnlockAvailable && !root.authenticatingPassword
          cursorShape: enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
          onClicked: {
            root.noteActivity()
            root.faceScanRequested()
            root.forcePasswordFocus()
          }
        }
      }

      Rectangle {
        id: faceDetailPill
        objectName: "faceDetailCaption"
        readonly property string captionText: root.faceState === "scanning"
          ? FaceUnlockModel.faceDetailCaption(root.faceDetail)
          : ""
        anchors.top: avatarContainer.bottom
        anchors.topMargin: 18
        anchors.horizontalCenter: parent.horizontalCenter
        width: faceDetailLabel.implicitWidth + 24
        height: 30
        radius: height / 2
        color: Qt.rgba(0, 0, 0, 0.42)
        border.width: 1
        border.color: Qt.rgba(1, 1, 1, 0.16)
        opacity: (!root.showCredentials && captionText.length > 0) ? 1 : 0
        visible: opacity > 0.01
        Behavior on opacity { NumberAnimation { duration: Style.duration(160); easing.type: Easing.OutCubic } }

        Text {
          id: faceDetailLabel
          textFormat: Text.PlainText
          anchors.centerIn: parent
          text: faceDetailPill.captionText
          color: root.glassText
          font.family: Style.font.family
          font.pixelSize: 13
          font.weight: Font.Medium
        }
      }

      Column {
        id: credentialsBlock
        anchors.top: avatarContainer.bottom
        anchors.topMargin: 18
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: 18
        opacity: root.showCredentials ? 1 : 0
        transform: Translate {
          y: root.showCredentials ? 0 : 12
          Behavior on y { NumberAnimation { duration: Style.duration(220); easing.type: Easing.OutCubic } }
        }
        Behavior on opacity { NumberAnimation { duration: Style.duration(root.showCredentials ? 220 : 140); easing.type: Easing.OutCubic } }

        Text {
          textFormat: Text.PlainText
          anchors.horizontalCenter: parent.horizontalCenter
          text: root.displayName
          color: root.glassText
          font.family: Style.font.family
          font.pixelSize: 22
          font.weight: Font.Medium
        }

        Item { width: 1; height: 2 }

        Row {
          anchors.horizontalCenter: parent.horizontalCenter
          spacing: 10

        Rectangle {
          id: inputField
          width: root.fieldWidth
          height: root.fieldHeight
          radius: height / 2
          color: root.glass
          border.width: root.errorState ? 2 : (passwordInput.activeFocus ? 1 : 0)
          border.color: root.errorState ? root.errorColor : Qt.rgba(1, 1, 1, 0.45)
          clip: true

          TextInput {
            id: passwordInput
            anchors.fill: parent
            anchors.leftMargin: 22
            anchors.rightMargin: 22 + root.fingerprintReserve
            verticalAlignment: TextInput.AlignVCenter
            horizontalAlignment: TextInput.AlignLeft
            activeFocusOnPress: true
            clip: true
            // Keep enabled while inputEnabled is true so Qt never drops keyboard
            // focus during a face scan or password check; readOnly blocks edits
            // while a typed password is being verified.
            enabled: root.inputEnabled
            readOnly: root.checkingPassword
            echoMode: TextInput.Password
            passwordCharacter: "●"
            passwordMaskDelay: 0
            color: root.glassText
            selectionColor: Commons.Color.lock.selection
            selectedTextColor: root.glassText
            font.family: Style.font.family
            font.pixelSize: text.length > 0 ? Math.max(1, Math.floor(root.passwordDotFontSize * root.passwordDotScale)) : root.fieldFontSize
            font.letterSpacing: text.length > 0 ? root.passwordDotLetterSpacing * root.passwordDotScale : 0
            cursorVisible: activeFocus && root.showPasswordCursor
            cursorDelegate: Rectangle {
              width: 2
              color: root.glassText
              visible: passwordInput.cursorVisible
            }

            onTextChanged: {
              if (!root.syncingPasswordText) root.passwordTextEdited(text)
              if (text.length > 0) root.noteActivity()
              if (text.length > 0 && root.failureMessage.length > 0) root.clearFailureRequested()
            }

            onAccepted: root.submitCurrent()

            // Middle-click pastes the primary selection; swallow it.
            MouseArea {
              anchors.fill: parent
              enabled: root.showCredentials
              acceptedButtons: Qt.MiddleButton
              onPressed: function(mouse) { mouse.accepted = true }
            }

            // Clicking over the hidden field in ambient/scanning mode wakes and
            // reveals the view instead of silently swallowing the click.
            MouseArea {
              anchors.fill: parent
              enabled: !root.showCredentials
              onClicked: {
                root.noteActivity()
                root.forcePasswordFocus()
              }
            }

            Keys.onPressed: function(event) {
              // Typed characters show the view anyway, through the non-empty field.
              if (root.activateOnAnyInput || root.podShown
                  || event.key === Qt.Key_Return || event.key === Qt.Key_Enter)
                root.noteActivity()
              else
                root.wakeRequested()
              if (event.isAutoRepeat && root.dropsAutoRepeat(event.key)) {
                event.accepted = true
                return
              }
              // No paste: Qt would read the whole clipboard on the UI thread
              // before applying any length limit. Ctrl+V, Shift+Insert and the
              // Paste key all match StandardKey.Paste.
              if (event.matches(StandardKey.Paste)
                  || (event.key === Qt.Key_Insert && (event.modifiers & Qt.ShiftModifier))) {
                event.accepted = true
                return
              }
              if (event.key === Qt.Key_Escape || (event.modifiers & Qt.ControlModifier && event.key === Qt.Key_U)) {
                root.passwordTextEdited("")
                event.accepted = true
                return
              }
              // The lock surface can miss the compositor's Num Lock state, so the
              // keypad arrives as navigation keys; type the digit it is labelled with.
              var digit = root.keypadDigit(event)
              if (digit !== "") {
                passwordInput.insert(passwordInput.cursorPosition, digit)
                event.accepted = true
              }
            }
          }

          Text {
            textFormat: Text.PlainText
            anchors.fill: passwordInput
            anchors.leftMargin: 2
            text: root.checkingPassword ? Commons.I18n.t("lock.checking") : root.placeholderText
            visible: passwordInput.text.length === 0
            color: root.glassTextDim
            font.family: Style.font.family
            font.pixelSize: root.fieldFontSize
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
          }

          Text {
            id: fingerprintIcon
            objectName: "fingerprintIndicator"
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.rightMargin: 18
            anchors.verticalCenter: parent.verticalCenter
            visible: root.fingerprintConfigured
            text: root.fingerprintUnavailable ? "󰺱" : "󰈷"
            color: root.fingerprintUnavailable ? root.errorColor : root.glassTextDim
            font.family: Style.font.family
            font.pixelSize: 18
          }
        }

        Rectangle {
          id: submitButton
          width: root.fieldHeight
          height: root.fieldHeight
          radius: width / 2
          readonly property bool active: passwordInput.text.length > 0 && !root.checkingPassword
          color: active ? (submitMouse.containsMouse ? Qt.lighter(Commons.Color.accent, 1.15) : Commons.Color.accent)
                        : (submitMouse.containsMouse ? root.glassHover : root.glass)

          Text {
            textFormat: Text.PlainText
            anchors.centerIn: parent
            text: root.authenticatingPassword ? "󰔟" : "󰁔"
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 20
          }

          MouseArea {
            id: submitMouse
            anchors.fill: parent
            enabled: root.showCredentials
            hoverEnabled: true
            cursorShape: Qt.PointingHandCursor
            onClicked: {
              root.noteActivity()
              if (submitButton.active || (root.faceUnlockAvailable && !root.authenticatingPassword)) root.submitCurrent()
              root.forcePasswordFocus()
            }
          }
        }
      }

        Text {
          objectName: "lockFailureMessage"
          textFormat: Text.PlainText
          anchors.horizontalCenter: parent.horizontalCenter
          width: root.fieldWidth + root.fieldHeight + 10
          horizontalAlignment: Text.AlignHCenter
          wrapMode: Text.WordWrap
          visible: text.length > 0
          text: root.errorState
            ? root.failureMessage
            : ((root.fingerprintConfigured && root.fingerprintUnavailable) ? Commons.I18n.t("lock.fingerprintUnavailable") : "")
          // White with a soft shadow stays readable on any wallpaper.
          color: "white"
          font.family: Style.font.family
          font.pixelSize: 13
          layer.enabled: visible
          layer.effect: MultiEffect {
            shadowEnabled: true
            shadowColor: "#b0000000"
            shadowBlur: 0.4
            shadowVerticalOffset: 1
            shadowHorizontalOffset: 0
          }
        }
      }
    }

    // ---- Bottom-right: shut down + status ----
    Row {
      anchors.right: parent.right
      anchors.bottom: parent.bottom
      anchors.rightMargin: root.edgeMargin - 12
      anchors.bottomMargin: root.edgeMargin - 4
      spacing: 8

      Rectangle {
        height: root.shelfHeight
        width: powerRow.implicitWidth + 32
        radius: height / 2
        color: powerMouse.containsMouse ? root.glassHover : root.glass

        Row {
          id: powerRow
          anchors.centerIn: parent
          spacing: 10

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: "󰐥"
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 16
          }

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: strings.t("shutDown")
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 14
          }
        }

        MouseArea {
          id: powerMouse
          anchors.fill: parent
          hoverEnabled: true
          cursorShape: Qt.PointingHandCursor
          onClicked: {
            root.noteActivity()
            if (root.inputEnabled) powerOff.running = true
          }
        }
      }

      Rectangle {
        height: root.shelfHeight
        width: statusRow.implicitWidth + 28
        radius: height / 2
        color: root.glass
        visible: root.batteryPercent >= 0

        Row {
          id: statusRow
          anchors.centerIn: parent
          spacing: 6

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: root.batteryIcon()
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 16
          }

          Text {
            textFormat: Text.PlainText
            anchors.verticalCenter: parent.verticalCenter
            text: Commons.I18n.formatNumber(root.batteryPercent, 0) + "%"
            color: root.glassText
            font.family: Style.font.family
            font.pixelSize: 14
          }
        }
      }
    }

    // ---- Active Photometric Screen-Flash Liveness Overlay ----
    Connections {
      target: root.Window.window ? root.Window.window : null
      function onFrameSwapped() {
        if (root.loadBackground) root.framePresented()
        flashOverlay.ackCurrentStep()
      }
    }

    FrameAnimation {
      running: root.loadBackground && root.awaitingFrameAck
      onTriggered: root.framePresented()
    }

    // Subtle Windows-Hello-style top-center indicator directly below the webcam:
    // stays over the sharp ambient wallpaper without blurring or revealing the profile photo.
    Rectangle {
      id: topFacePill
      objectName: "topFaceIndicator"
      readonly property bool active: root.faceTopMinimal
        && !root.showCredentials
        && (root.faceState === "scanning" || root.faceState === "success")
      readonly property string captionText: root.faceState === "scanning"
        ? FaceUnlockModel.faceDetailCaption(root.faceDetail)
        : ""
      readonly property bool hasCaption: captionText.length > 0

      anchors.top: parent.top
      anchors.topMargin: 22
      anchors.horizontalCenter: parent.horizontalCenter
      height: 38
      width: hasCaption ? (38 + topFaceLabel.implicitWidth + 14) : 38
      radius: height / 2
      color: root.faceState === "success" ? Qt.rgba(1, 1, 1, 0.20) : Qt.rgba(0, 0, 0, 0.36)
      border.width: 1
      border.color: root.faceState === "success" ? Qt.rgba(1, 1, 1, 0.50) : Qt.rgba(1, 1, 1, 0.16)
      opacity: active ? 1.0 : 0.0
      scale: active ? 1.0 : 0.95
      visible: opacity > 0.01

      Behavior on width { NumberAnimation { duration: Style.duration(180); easing.type: Easing.OutCubic } }
      Behavior on opacity { NumberAnimation { duration: Style.duration(topFacePill.active ? 180 : 120); easing.type: Easing.OutCubic } }
      Behavior on scale { NumberAnimation { duration: Style.duration(180); easing.type: Easing.OutCubic } }
      Behavior on color { ColorAnimation { duration: Style.duration(140) } }
      Behavior on border.color { ColorAnimation { duration: Style.duration(140) } }

      Row {
        anchors.verticalCenter: parent.verticalCenter
        anchors.left: parent.left
        anchors.leftMargin: 7
        spacing: 8

        Item {
          width: 24
          height: 24
          anchors.verticalCenter: parent.verticalCenter

          property real orbitPhase: 0.0
          onOrbitPhaseChanged: topFaceCanvas.requestPaint()

          NumberAnimation on orbitPhase {
            from: 0.0
            to: 1.0
            duration: Style.duration(1250)
            loops: Animation.Infinite
            running: topFacePill.active && root.faceState === "scanning" && Style.duration(1250) > 0
          }

          Connections {
            target: root
            function onFaceStateChanged() { topFaceCanvas.requestPaint() }
          }

          Canvas {
            id: topFaceCanvas
            anchors.fill: parent
            antialiasing: true
            onPaint: {
              var ctx = getContext("2d")
              ctx.clearRect(0, 0, width, height)
              var cx = width / 2
              var cy = height / 2
              var r = 9.5

              if (root.faceState === "success") {
                // Crisp unlocked ring + minimal checkmark
                ctx.beginPath()
                ctx.arc(cx, cy, r, 0, Math.PI * 2)
                ctx.strokeStyle = "rgba(255, 255, 255, 0.92)"
                ctx.lineWidth = 1.75
                ctx.stroke()

                ctx.beginPath()
                ctx.moveTo(cx - 4.0, cy + 0.3)
                ctx.lineTo(cx - 1.2, cy + 3.2)
                ctx.lineTo(cx + 4.4, cy - 2.8)
                ctx.strokeStyle = "#ffffff"
                ctx.lineWidth = 2.0
                ctx.lineCap = "round"
                ctx.lineJoin = "round"
                ctx.stroke()
              } else {
                // Subtle resting ring
                ctx.beginPath()
                ctx.arc(cx, cy, r, 0, Math.PI * 2)
                ctx.strokeStyle = "rgba(255, 255, 255, 0.24)"
                ctx.lineWidth = 1.6
                ctx.stroke()

                // Orbiting white shimmer arc
                var start = (parent.orbitPhase * Math.PI * 2) - Math.PI / 2
                var sweep = Math.PI * 0.72
                ctx.beginPath()
                ctx.arc(cx, cy, r, start, start + sweep)
                ctx.strokeStyle = "rgba(255, 255, 255, 0.92)"
                ctx.lineWidth = 1.85
                ctx.lineCap = "round"
                ctx.stroke()

                // Subtle centered eye/camera dot
                ctx.beginPath()
                ctx.arc(cx, cy, 2.2, 0, Math.PI * 2)
                ctx.fillStyle = "rgba(255, 255, 255, 0.78)"
                ctx.fill()
              }
            }
          }
        }

        Text {
          id: topFaceLabel
          textFormat: Text.PlainText
          anchors.verticalCenter: parent.verticalCenter
          visible: topFacePill.hasCaption
          text: topFacePill.captionText
          color: root.glassText
          font.family: Style.font.family
          font.pixelSize: 12
          font.weight: Font.Medium
        }
      }
    }

    Item {
      id: flashOverlay
      objectName: "faceFlashOverlay"
      anchors.fill: parent
      z: 100
      enabled: false
      visible: activeStep !== null

      property int currentChallengeId: -1
      property int currentStepIndex: -1
      property var activeSteps: []
      property var activeStep: null
      property bool stepAcked: false
      readonly property string activePattern: activeStep ? String(activeStep.pattern || "") : ""
      readonly property real activeOpacity: activeStep && activeStep.opacity !== undefined
        ? Math.max(0.0, Math.min(1.0, Number(activeStep.opacity)))
        : 0.48

      function applyChallenge(challenge) {
        flashStepTimer.stop()
        flashAckFallbackTimer.stop()
        if (!challenge || !Array.isArray(challenge.steps) || challenge.steps.length === 0) {
          currentChallengeId = -1
          currentStepIndex = -1
          activeSteps = []
          activeStep = null
          stepAcked = false
          return
        }
        currentChallengeId = Number(challenge.challenge_id)
        activeSteps = challenge.steps
        showStep(0)
      }

      function showStep(idx) {
        flashStepTimer.stop()
        flashAckFallbackTimer.stop()
        if (idx < 0 || idx >= activeSteps.length) {
          currentStepIndex = -1
          activeStep = null
          stepAcked = false
          return
        }
        currentStepIndex = idx
        stepAcked = false
        activeStep = activeSteps[idx]
        var dur = activeStep && activeStep.duration_ms ? Number(activeStep.duration_ms) : 100
        flashStepTimer.interval = Math.max(40, dur)
        flashStepTimer.restart()
        flashAckFallbackTimer.restart()
      }

      function ackCurrentStep() {
        if (!visible || !activeStep || stepAcked || currentChallengeId < 0 || currentStepIndex < 0) return
        stepAcked = true
        flashAckFallbackTimer.stop()
        root.flashStepRendered(currentChallengeId, currentStepIndex)
      }

      Timer {
        id: flashStepTimer
        repeat: false
        onTriggered: flashOverlay.showStep(flashOverlay.currentStepIndex + 1)
      }

      Timer {
        id: flashAckFallbackTimer
        interval: 16
        repeat: false
        onTriggered: flashOverlay.ackCurrentStep()
      }

      Rectangle {
        id: flashGradientOverlay
        anchors.fill: parent
        readonly property bool isLeft: flashOverlay.activePattern === "left_bright"
        readonly property real peakAlpha: flashOverlay.activeOpacity
        gradient: Gradient {
          orientation: Gradient.Horizontal
          GradientStop {
            position: 0.0
            color: flashGradientOverlay.isLeft
              ? Qt.rgba(1.0, 250.0 / 255.0, 244.0 / 255.0, flashGradientOverlay.peakAlpha)
              : Qt.rgba(0.0, 0.0, 0.0, 0.0)
          }
          GradientStop {
            position: 0.42
            color: flashGradientOverlay.isLeft
              ? Qt.rgba(1.0, 250.0 / 255.0, 244.0 / 255.0, flashGradientOverlay.peakAlpha * 0.55)
              : Qt.rgba(0.0, 0.0, 0.0, 0.0)
          }
          GradientStop {
            position: 0.58
            color: flashGradientOverlay.isLeft
              ? Qt.rgba(0.0, 0.0, 0.0, 0.0)
              : Qt.rgba(1.0, 250.0 / 255.0, 244.0 / 255.0, flashGradientOverlay.peakAlpha * 0.55)
          }
          GradientStop {
            position: 1.0
            color: flashGradientOverlay.isLeft
              ? Qt.rgba(0.0, 0.0, 0.0, 0.0)
              : Qt.rgba(1.0, 250.0 / 255.0, 244.0 / 255.0, flashGradientOverlay.peakAlpha)
          }
        }
      }
    }
  }
}
