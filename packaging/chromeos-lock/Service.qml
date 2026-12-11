import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Services.Pam
import Quickshell.Services.UPower
import Quickshell.Wayland
import qs.Commons
import qs.Commons as Commons
import "FingerprintModel.js" as FingerprintModel
import "FaceUnlockModel.js" as FaceUnlockModel

Item {
  id: root

  property var shell: null
  property string omarchyPath: ""

  readonly property string home: Quickshell.env("HOME")
  readonly property string stateHome: home + "/.local/state"
  readonly property string userName: Quickshell.env("USER") || Quickshell.env("LOGNAME")
  readonly property string currentBackgroundLink: stateHome + "/omarchy/current/background"

  // Options live inline on this plugin's entry in ~/.config/omarchy/shell.json:
  //   { "id": "ivancorrea.chromeos-lock", "weather": true, "keepScreenOnAC": true,
  //     "activateOnAnyInput": true }
  readonly property string pluginId: "ivancorrea.chromeos-lock"
  property var pluginSettings: ({})
  // Weather stays off until shell.json has been read, so a saved
  // "weather": false is in effect before any request can be made.
  property bool pluginSettingsLoaded: false
  readonly property bool weatherEnabled: pluginSettingsLoaded && pluginSettings.weather !== false
  readonly property bool keepScreenOnAC: pluginSettings.keepScreenOnAC !== false
  readonly property bool activateOnAnyInput: pluginSettings.activateOnAnyInput !== false
  property bool faceAutoStartOverrideSet: false
  property bool faceAutoStartOverride: true
  readonly property bool faceAutoStart: faceAutoStartOverrideSet ? faceAutoStartOverride : (pluginSettings.faceAutoStart !== false)
  readonly property bool faceAutoStartOnLidOpen: pluginSettings.faceAutoStartOnLidOpen !== false
  property string faceDropStyleOverride: ""
  readonly property string faceDropStyle: faceDropStyleOverride.length > 0 ? faceDropStyleOverride : (pluginSettings.faceDropStyle === "top" ? "top" : "subtle")
  property string faceStyleOverride: ""
  readonly property string faceStyle: faceStyleOverride.length > 0 ? faceStyleOverride : (pluginSettings.faceStyle === "top" ? "top" : "avatar")
  readonly property var facePamModuleSetting: pluginSettings.facePamModule !== undefined ? pluginSettings.facePamModule : ""
  readonly property string detectedFaceEngine: passwordPamConfigured
    ? FaceUnlockModel.detectPamFaceModule(passwordPamText, facePamModuleSetting)
    : ""
  readonly property bool faceUnlockAvailable: pluginSettings.faceUnlock === false
    ? false
    : (pluginSettings.faceUnlock === true ? passwordPamConfigured : detectedFaceEngine.length > 0)
  readonly property string faceEngine: faceUnlockAvailable
    ? (detectedFaceEngine.length > 0 ? detectedFaceEngine : "custom")
    : ""

  function readPluginSettings(raw) {
    var next = {}
    try {
      var config = JSON.parse(raw)
      var entries = config && Array.isArray(config.plugins) ? config.plugins : []
      for (var i = 0; i < entries.length; i++) {
        if (entries[i] && entries[i].id === pluginId) { next = entries[i]; break }
      }
    } catch (e) {
      return
    }
    pluginSettings = next
    pluginSettingsLoaded = true
  }

  FileView {
    path: root.home + "/.config/omarchy/shell.json"
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
    onLoaded: root.readPluginSettings(text())
  }

  property bool lockRequested: false
  property bool pendingSessionLock: false
  property bool authenticatingPassword: false
  property bool passwordAttemptSettled: true
  property bool passwordAttemptHadPassword: false
  property string passwordPamText: ""
  property string faceState: "hidden"
  property string faceDetail: ""
  property string pendingFaceDetail: ""
  property bool faceScanStarting: false
  property bool facePasswordPrompt: false
  property bool faceUnlockPending: false
  property bool faceAutoStartArmed: false
  readonly property int faceMinScanMs: faceDropStyle === "top" ? 200 : 150
  property double faceScanStartedAt: 0
  property double faceLastPrewarmAtMs: 0
  readonly property string faceUiSocketPath: Quickshell.env("MIRU_UI_SOCKET") || Quickshell.env("FACEUNLOCK_UI_SOCKET") || "/run/miru/ui.sock"
  property bool faceUiSubscribed: false
  property var faceUiLastLockState: null
  property var faceUiLastDisplayReady: null
  property bool displayFrameRendered: false
  property bool faceDisplayBlanked: false
  property double faceLastFailureAtMs: 0
  readonly property int faceRetryCooldownMs: 2500
  property var activeFlashChallenge: null
  readonly property bool displayReadyForFlash: currentlyLocked() && sessionLock.secure && hasRealScreen() && displayFrameRendered && !faceDisplayBlanked
  property bool fingerprintAuthenticating: false
  property bool passwordPamConfigured: false
  property bool fingerprintConfigured: false
  property int fingerprintUnreachedStreak: 0
  property bool fingerprintAttemptReachedDevice: false
  property bool fingerprintAttemptFastError: false
  property double fingerprintAttemptPromptedAtMs: 0
  property double fingerprintLastNudgeMs: 0
  property double fingerprintLastSettleMs: 0
  property double fingerprintResumedAtMs: 0
  property int fingerprintProbeStreak: 0
  // While the lock has the displays off no new attempt starts, so the reader
  // isn't held awake all night; any wake starts it again.
  property bool fingerprintPaused: false
  // The sleep watch is stopped while paused, so a sleep seen after the
  // pre-suspend lock request is marked here instead.
  property bool fingerprintSleptWhilePaused: false
  // When the armed retry is due, so time spent blank counts toward it.
  property double fingerprintRetryDueMs: 0
  // The backoff the armed retry was set to; a wake shortens the timer to the
  // remaining wait, so the input guard reads the tier from here instead.
  property int fingerprintRetryBackoffMs: 0
  // Outputs the lock last saw, so only a display arriving counts as a wake.
  property int knownScreenCount: 0
  property bool previewVisible: false
  property string enteredPassword: ""
  property string pendingPassword: ""
  property string failureMessage: ""
  property int failedAttempts: 0
  property string backgroundPath: ""
  property string videoPosterPath: ""
  property int backgroundVersion: 0
  // The wallpaper file's mtime and size. The lock caches its wallpaper by
  // version, so a file overwritten in place must bump the version too.
  property string backgroundSignature: ""
  property string lastEvent: "init"
  property string lastEventAt: ""
  readonly property bool videoBackground: Util.isVideoPath(backgroundPath)
  property bool strandedLock: false
  property bool strandedLockResolved: false

  readonly property bool locked: lockRequested || sessionLock.locked || sessionLock.secure

  // Decisions read the lock state afresh. A property binding that missed a change
  // notification once reported locked after an unlock, and a lock request before
  // suspend then took that for done and never locked the session.
  function currentlyLocked() {
    return lockRequested || sessionLock.locked || sessionLock.secure
  }
  readonly property bool authenticating: authenticatingPassword || fingerprintAuthenticating
  // A prompt clears the unavailable notice before the attempt finishes.
  readonly property bool fingerprintUnavailable: FingerprintModel.isUnavailable(fingerprintProbeStreak) || (fingerprintConfigured && (!fingerprintAttemptReachedDevice || fingerprintAttemptFastError) && FingerprintModel.isUnavailable(fingerprintUnreachedStreak))

  function realScreenCount() {
    var screens = Quickshell.screens || []
    var count = 0

    for (var i = 0; i < screens.length; i++) {
      var screen = screens[i]
      if (screen && screen.name && screen.width > 0 && screen.height > 0) count += 1
    }

    return count
  }

  function hasRealScreen() {
    return realScreenCount() > 0
  }

  function queueSessionLock() {
    pendingSessionLock = true
    if (!sessionLockStabilizeTimer.running) logEvent("lock-pending: screen-stabilizing")
    sessionLockStabilizeTimer.restart()
    if (!pendingSessionLockTimer.running) pendingSessionLockTimer.start()
  }

  function requestSessionLock() {
    if (!lockRequested || sessionLock.locked || sessionLock.secure) return
    if (sessionLockStabilizeTimer.running) return

    if (!hasRealScreen()) {
      if (!pendingSessionLock || lastEvent !== "lock-pending: no-real-screen") logEvent("lock-pending: no-real-screen")
      pendingSessionLock = true
      if (!pendingSessionLockTimer.running) pendingSessionLockTimer.start()
      return
    }

    pendingSessionLock = false
    pendingSessionLockTimer.stop()
    sessionLock.locked = true
  }

  // ext-session-lock outlives its client, and a restart carries no lock over, so
  // a session locked this early may be an orphan behind Hyprland's failsafe. It
  // may also be another shell's live lock, which Hyprland would let this one
  // take over and then strand on exit, so the helper answers undetermined while
  // another locker runs. Outputs are often still absent here, so ask until the
  // answer means something.
  function checkStrandedLock() {
    if (strandedLockResolved || strandedLockCheckProc.running) return

    // A lock this shell took is nobody's orphan.
    if (currentlyLocked()) {
      strandedLockResolved = true
      return
    }

    strandedLockCheckProc.running = true
  }

  function recoverStrandedLock() {
    if (!strandedLock || currentlyLocked() || !passwordPamConfigured) return

    strandedLock = false
    logEvent("lock-stranded: recovering")
    beginLock()
  }

  function refreshBackground() {
    if (!readlinkProc.running) readlinkProc.running = true
  }

  function refreshPoster() {
    if (!root.videoBackground) {
      root.videoPosterPath = ""
      return
    }
    if (posterProc.running) return
    posterProc.sourcePath = root.backgroundPath
    posterProc.running = true
  }

  function refreshFingerprintStatus() {
    if (!fingerprintCheckProc.running) fingerprintCheckProc.running = true
  }

  // Only definitive enrollment results may disable authentication.
  function applyFingerprintProbe(text) {
    var status = FingerprintModel.classifyProbe(text)
    if (status === "unknown") {
      if (fingerprintConfigured) return
      fingerprintProbeStreak += 1
      if (lockRequested) {
        fingerprintRecheckTimer.interval = FingerprintModel.retryDelayMs(fingerprintProbeStreak)
        fingerprintRecheckTimer.restart()
      }
      return
    }
    fingerprintProbeStreak = 0
    fingerprintRecheckTimer.stop()
    fingerprintConfigured = status === "yes"
    if (lockRequested && fingerprintConfigured) {
      // A pending retry already owns the next attempt.
      if (!fingerprintRetryTimer.running) startFingerprint()
    } else if (!fingerprintConfigured) {
      // abort() delivers no completion signal, so close the attempt here
      // too; settle returns before arming a retry while unconfigured.
      if (fingerprintPam.active) fingerprintPam.abort()
      settleFingerprintAttempt()
      fingerprintRetryTimer.stop()
    }
  }

  function logEvent(event) {
    lastEvent = event
    lastEventAt = new Date().toISOString()
    console.log("omarchy lock " + lastEventAt + " " + event)
  }

  function beginFaceScan() {
    faceScanStartDelayTimer.stop()
    faceScanStarting = false
    if (faceState === "scanning") return
    faceState = "scanning"
    faceDetail = ""
    facePasswordPrompt = false
    faceUnlockPending = false
    faceScanStartedAt = Date.now()
    faceHideTimer.stop()
    faceUnlockTimer.stop()
    faceSuccessTimer.stop()
  }

  function faceInFailureCooldown() {
    return faceLastFailureAtMs > 0 && (Date.now() - faceLastFailureAtMs) < faceRetryCooldownMs
  }

  function sendFaceUiCommand(verb, payload) {
    if (!faceUiSocket.connected) {
      if (faceUnlockAvailable) faceUiSocket.connected = true
      return false
    }
    faceUiSocket.write(JSON.stringify({ verb: verb, payload: payload || {} }) + "\n")
    faceUiSocket.flush()
    return true
  }

  function syncFaceLockState(force) {
    if (!faceUiSocket.connected) return
    var lockedNow = currentlyLocked()
    if (!force && faceUiLastLockState === lockedNow) return
    if (sendFaceUiCommand("lock_state", { locked: lockedNow })) faceUiLastLockState = lockedNow
  }

  function syncFaceDisplayReady(force) {
    if (!faceUiSocket.connected) return
    var readyNow = displayReadyForFlash
    if (!force && faceUiLastDisplayReady === readyNow) return
    if (sendFaceUiCommand("display_ready", { ready: readyNow })) faceUiLastDisplayReady = readyNow
  }

  function sendFaceFlashAck(challengeId, stepIdx) {
    sendFaceUiCommand("flash_ack", {
      challenge_id: challengeId,
      step_idx: stepIdx,
      ts_ms: Date.now()
    })
  }

  function setFaceDetailDebounced(nextDetail) {
    var d = String(nextDetail || "")
    if (d !== "eyes_closed" && d !== "look_at_screen") {
      faceDetailDelayTimer.stop()
      pendingFaceDetail = ""
      faceDetail = ""
      return
    }
    if (faceDetail === d) return
    if (pendingFaceDetail === d && faceDetailDelayTimer.running) return
    pendingFaceDetail = d
    faceDetailDelayTimer.restart()
  }

  function handleFaceUiLine(rawLine) {
    var msg = FaceUnlockModel.parseUiEvent(rawLine)
    if (!msg) return
    if (msg.event === "state") {
      if (msg.state === "scanning") {
        var nextDetail = msg.detail ? String(msg.detail) : ""
        if (lockRequested && passwordPam.active && !passwordPam.responseRequired && pendingPassword.length === 0) {
          beginFaceScan()
          setFaceDetailDebounced(nextDetail)
        } else if (faceState === "scanning") {
          setFaceDetailDebounced(nextDetail)
        }
      } else if (msg.state === "idle" || msg.state === "unlocked" || msg.state === "failed") {
        setFaceDetailDebounced("")
        activeFlashChallenge = null
      }
    } else if (msg.event === "flash_challenge") {
      if (!currentlyLocked() || !sessionLock.secure) return
      if (msg.challenge_id === undefined || !Array.isArray(msg.steps)) return
      activeFlashChallenge = {
        challenge_id: Number(msg.challenge_id),
        steps: msg.steps
      }
    }
  }

  function faceScanMissed() {
    var wasScanning = (faceState === "scanning" || faceScanStarting)
    faceScanStartDelayTimer.stop()
    faceScanStarting = false
    faceUnlockPending = false
    activeFlashChallenge = null
    faceUnlockTimer.stop()
    faceSuccessTimer.stop()
    if (wasScanning && pendingPassword.length === 0) faceLastFailureAtMs = Date.now()
    if (faceState !== "scanning") return
    faceState = "failure"
    setFaceDetailDebounced("")
    faceHideTimer.restart()
  }

  function faceScanSucceeded() {
    faceUnlockPending = true
    activeFlashChallenge = null
    faceLastFailureAtMs = 0
    var wait = faceMinScanMs - (Date.now() - faceScanStartedAt)
    if (wait > 0) {
      faceSuccessTimer.interval = wait
      faceSuccessTimer.restart()
      return
    }
    showFaceSuccess()
  }

  function showFaceSuccess() {
    faceState = "success"
    setFaceDetailDebounced("")
    faceHideTimer.stop()
    faceUnlockTimer.restart()
  }

  function clearFace() {
    faceScanStartDelayTimer.stop()
    faceScanStarting = false
    faceState = "hidden"
    setFaceDetailDebounced("")
    facePasswordPrompt = false
    faceUnlockPending = false
    faceAutoStartArmed = false
    activeFlashChallenge = null
    faceHideTimer.stop()
    faceUnlockTimer.stop()
    faceSuccessTimer.stop()
    faceAutoStartTimer.stop()
    faceLidAutoStartTimer.stop()
  }

  function abortPendingPasswordPrompt() {
    if (!passwordPam.active) return
    passwordAttemptSettled = true
    passwordAttemptHadPassword = false
    authenticatingPassword = false
    pendingPassword = ""
    facePasswordPrompt = false
    passwordPam.abort()
  }

  function handlePamMessage() {
    if (root.faceUnlockAvailable
        && pendingPassword.length === 0
        && FaceUnlockModel.isFaceInfoMessage(passwordPam.message, passwordPam.responseRequired, passwordPam.messageIsError)) {
      beginFaceScan()
    } else if (passwordPam.responseRequired) {
      faceScanMissed()
      facePasswordPrompt = true
      if (pendingPassword.length === 0) authenticatingPassword = false
    }
    respondToPasswordPrompt()
  }

  function resetAuthenticationState() {
    enteredPassword = ""
    pendingPassword = ""
    failureMessage = ""
    failedAttempts = 0
    authenticatingPassword = false
    passwordAttemptSettled = true
    passwordAttemptHadPassword = false
    clearFace()
    fingerprintAuthenticating = false
    fingerprintUnreachedStreak = 0
    fingerprintAttemptFastError = false
    fingerprintAttemptPromptedAtMs = 0
    fingerprintLastNudgeMs = 0
    fingerprintLastSettleMs = 0
    fingerprintResumedAtMs = 0
    fingerprintProbeStreak = 0
    fingerprintPaused = false
    fingerprintSleptWhilePaused = false
    fingerprintRecheckTimer.stop()
    fingerprintRetryTimer.stop()
    fingerprintReachTimer.stop()
    fingerprintResumeTimer.stop()
    if (passwordPam.active) passwordPam.abort()
    if (fingerprintPam.active) fingerprintPam.abort()
  }

  function beginLock() {
    if (!passwordPamConfigured) {
      logEvent("lock-denied: missing-pam")
      return false
    }

    resetAuthenticationState()
    faceLastFailureAtMs = 0
    faceDisplayBlanked = false
    displayFrameRendered = false
    lockRequested = true
    syncFaceLockState(false)
    syncFaceDisplayReady(false)
    armBlankTimer()
    faceAutoStartArmed = faceUnlockAvailable && faceAutoStart
    logEvent("lock-requested")
    queueSessionLock()

    Qt.callLater(function() {
      root.refreshBackground()
      root.refreshFingerprintStatus()
    })

    return true
  }

  function finishUnlock() {
    if (!root.currentlyLocked()) return

    lockRequested = false
    pendingSessionLock = false
    faceLastFailureAtMs = 0
    faceDisplayBlanked = false
    displayFrameRendered = false
    sessionLockStabilizeTimer.stop()
    pendingSessionLockTimer.stop()
    resetAuthenticationState()
    idleBlankTimer.stop()
    sessionLock.locked = false
    syncFaceLockState(false)
    syncFaceDisplayReady(false)
    logEvent("unlocked")
    runWake()
  }

  function armBlankTimer(delayMs) {
    var now = Date.now()
    var targetMs = delayMs || idleBlankTimer.idleMs
    if (idleBlankTimer.running && idleBlankTimer.armedAt > 0) {
      var elapsedMs = now - idleBlankTimer.armedAt
      if (elapsedMs > idleBlankTimer.interval + 2000) targetMs = Math.max(targetMs, idleBlankTimer.resumeMs)
      else if (elapsedMs >= 0 && idleBlankTimer.interval - elapsedMs > targetMs) return
    }
    idleBlankTimer.interval = targetMs
    idleBlankTimer.armedAt = now
    idleBlankTimer.restart()
  }

  function triggerLidOpenFaceScan() {
    if (!lockRequested || !faceUnlockAvailable || !faceAutoStartOnLidOpen) return
    if (enteredPassword.length > 0 || authenticatingPassword || faceUnlockPending || faceInFailureCooldown()) return
    var nowPrewarm = Date.now()
    if (nowPrewarm - faceLastPrewarmAtMs >= 500) {
      faceLastPrewarmAtMs = nowPrewarm
      sendFaceUiCommand("prewarm", { reason: "lid_open" })
    }
    faceLidAutoStartTimer.restart()
  }

  function runWake(delayMs) {
    if (lockRequested && fingerprintPaused && fingerprintResumeTimer.running
        && FingerprintModel.spannedSleep(Date.now() - fingerprintResumeTimer.lastTickMs, fingerprintResumeTimer.interval)) {
      fingerprintResumeTimer.stop()
      fingerprintSleptWhilePaused = true
      delayMs = Math.max(delayMs || 0, idleBlankTimer.resumeMs)
    }
    var wasBlanked = faceDisplayBlanked
    faceDisplayBlanked = false
    if (!wakeProcess.running) wakeProcess.running = true
    if (lockRequested) {
      armBlankTimer(delayMs)
      // Only prewarm from runWake when faceAutoStart is enabled and waking from
      // a blanked display — never when first locking, bumping the mouse, or typing.
      if (faceUnlockAvailable && faceAutoStart && wasBlanked) {
        var nowPrewarm = Date.now()
        if (nowPrewarm - faceLastPrewarmAtMs >= 500) {
          faceLastPrewarmAtMs = nowPrewarm
          sendFaceUiCommand("prewarm", { reason: "lid_open" })
        }
      }
    }
    resumeFingerprint()
    nudgeFingerprint()
    if (lockRequested && faceUnlockAvailable && faceAutoStart
        && enteredPassword.length === 0 && !authenticatingPassword && !faceUnlockPending
        && !faceInFailureCooldown()) {
      faceAutoStartTimer.restart()
    }
  }

  // An attempt already running is left to finish under its own timeouts, so
  // a slow claim still completes; only the next one waits for a wake.
  function pauseFingerprint() {
    if (fingerprintPaused) return
    fingerprintPaused = true
    fingerprintRetryTimer.stop()
  }

  // The retry keeps whatever backoff was armed, counting the time spent blank,
  // so a failing reader still gets its idle window; after a sleep it recovers
  // at once, as the sleep watch does.
  function resumeFingerprint() {
    if (!fingerprintPaused) return
    fingerprintPaused = false
    if (fingerprintSleptWhilePaused) {
      fingerprintSleptWhilePaused = false
      noteFingerprintResumed()
      fingerprintRetryBackoffMs = FingerprintModel.MATCH_RETRY_MS
      fingerprintRetryTimer.interval = FingerprintModel.MATCH_RETRY_MS
    } else {
      fingerprintRetryTimer.interval = Math.max(FingerprintModel.MATCH_RETRY_MS, fingerprintRetryDueMs - Date.now())
    }
    if (lockRequested && fingerprintConfigured && !fingerprintAuthenticating) fingerprintRetryTimer.restart()
  }

  // A resume can light the panel with no input to wake the lock, so after a
  // lock request the reader comes back once a sleep is seen; the blank
  // countdown then pauses it again if nothing else happens. The idle service
  // repeats the same request without sleeping, so the sleep has to be seen.
  function noteSleepRequested() {
    if (!lockRequested || !fingerprintPaused) return
    // logind holds a suspend for its inhibitor delay, at most 15 seconds here.
    fingerprintResumeTimer.ticksLeft = 20
    fingerprintResumeTimer.lastTickMs = Date.now()
    fingerprintResumeTimer.restart()
  }

  // User activity advances retries without recreating a busy retry loop.
  function nudgeFingerprint() {
    if (!lockRequested) return
    if (!fingerprintConfigured && fingerprintRecheckTimer.running) {
      var now = Date.now()
      if (FingerprintModel.shouldNudge(now, fingerprintLastNudgeMs, now - FingerprintModel.IDLE_CLEAR_MS, fingerprintRecheckTimer.interval)) {
        fingerprintLastNudgeMs = now
        fingerprintRecheckTimer.interval = FingerprintModel.MATCH_RETRY_MS
        fingerprintRecheckTimer.restart()
      }
      return
    }
    if (!fingerprintConfigured) return
    if (fingerprintPam.active || fingerprintAuthenticating) return
    if (!fingerprintRetryTimer.running) return
    var now = Date.now()
    if (!FingerprintModel.shouldNudge(now, fingerprintLastNudgeMs, fingerprintLastSettleMs, fingerprintRetryBackoffMs)) return
    fingerprintLastNudgeMs = now
    armFingerprintRetry(FingerprintModel.MATCH_RETRY_MS)
  }


  function armFingerprintRetry(delayMs) {
    fingerprintRetryTimer.interval = delayMs
    fingerprintRetryBackoffMs = delayMs
    fingerprintRetryDueMs = Date.now() + delayMs
    if (!fingerprintPaused) fingerprintRetryTimer.restart()
  }

  // Reset pre-sleep failures while the resume hook restarts fprintd.
  function noteFingerprintResumed() {
    var now = Date.now()
    if (FingerprintModel.inResumeGrace(now, fingerprintResumedAtMs)) return
    logEvent("fingerprint-resume: streak=" + fingerprintUnreachedStreak)
    fingerprintResumedAtMs = now
    fingerprintUnreachedStreak = 0
  }

  // A suspended PAM conversation may be orphaned by the daemon restart.
  function restartFingerprintAfterSleep() {
    noteFingerprintResumed()
    if (fingerprintAuthenticating || fingerprintPam.active) {
      if (fingerprintPam.active) fingerprintPam.abort()
      settleFingerprintAttempt()
      return
    }
    if (!fingerprintRetryTimer.running) return
    armFingerprintRetry(FingerprintModel.MATCH_RETRY_MS)
  }

  function runBlank() {
    // With keepScreenOnAC (the default) the lock stays lit on AC power and
    // only blanks on battery.
    if (root.keepScreenOnAC && !UPower.onBattery) return
    faceDisplayBlanked = true
    displayFrameRendered = false
    syncFaceDisplayReady(false)
    pauseFingerprint()
    if (!blankProcess.running) blankProcess.running = true
  }

  function submitPassword(value) {
    var password = String(value || "")
    if (!lockRequested || faceUnlockPending) return

    if (password.length === 0) {
      if (!faceUnlockAvailable || authenticatingPassword) return
      faceLastFailureAtMs = 0
      runWake()
      startFaceScan()
      return
    }

    // If a face scan is currently running and the user typed a password and hit
    // Enter, store pendingPassword and immediately send cancel_auth over ui.sock
    // so faceunlockd aborts scanning and advances straight to pam_unix.
    if (passwordPam.active && !passwordPam.responseRequired) {
      runWake()
      failureMessage = ""
      pendingPassword = password
      passwordAttemptHadPassword = true
      sendFaceUiCommand("cancel_auth", { user: userName })
      return
    }

    if (authenticatingPassword && (faceState === "scanning" || faceScanStarting)) {
      runWake()
      failureMessage = ""
      pendingPassword = password
      passwordAttemptHadPassword = true
      if (passwordPam.active && passwordPam.responseRequired) {
        passwordAttemptSettled = false
        passwordPam.respond(password)
      }
      return
    }

    if (authenticatingPassword) return

    // A face scan may have already opened a PAM conversation and fallen through
    // to the password prompt: answer that conversation directly.
    if (passwordPam.active && passwordPam.responseRequired) {
      runWake()
      failureMessage = ""
      pendingPassword = password
      passwordAttemptHadPassword = true
      authenticatingPassword = true
      passwordAttemptSettled = false
      passwordPam.respond(password)
      return
    }

    runWake()
    pendingPassword = password
    passwordAttemptHadPassword = true
    failureMessage = ""
    authenticatingPassword = true
    startPasswordPam()
  }

  function startPasswordPam() {
    passwordAttemptSettled = false
    if (faceUnlockAvailable && pendingPassword.length > 0) {
      sendFaceUiCommand("skip_next_auth", { user: userName, ttl_ms: 2000 })
    }
    if (!passwordPam.start()) {
      settlePasswordAttempt(false)
      return
    }
    // Support silent PAM face engines that emit no info message before opening
    // the camera: if PAM stays busy without asking for a password, enter the
    // scanning UI automatically after SILENT_SCAN_DELAY_MS.
    if (faceUnlockAvailable && !passwordPam.responseRequired && pendingPassword.length === 0) {
      faceScanStartDelayTimer.restart()
    }
    Qt.callLater(handlePamMessage)
  }

  function startFaceScan() {
    if (!lockRequested || !faceUnlockAvailable || authenticatingPassword || faceUnlockPending) return
    if (!sessionLock.secure) return
    if (passwordPam.active && !passwordPam.responseRequired) return
    if (passwordPam.active && passwordPam.responseRequired) abortPendingPasswordPrompt()

    faceAutoStartTimer.stop()
    faceLidAutoStartTimer.stop()
    failureMessage = ""
    pendingPassword = ""
    passwordAttemptHadPassword = false
    faceScanStarting = true
    authenticatingPassword = true
    startPasswordPam()
  }

  function respondToPasswordPrompt() {
    if (!passwordPam.active || !passwordPam.responseRequired) return
    if (pendingPassword.length === 0) return
    passwordPam.respond(pendingPassword)
  }

  // PAM can report one failed attempt through both onError and onCompleted.
  // Only the first report for an attempt counts.
  function settlePasswordAttempt(success) {
    if (passwordAttemptSettled) return
    passwordAttemptSettled = true
    var hadPassword = passwordAttemptHadPassword
    passwordAttemptHadPassword = false
    pendingPassword = ""

    if (!lockRequested) {
      authenticatingPassword = false
      clearFace()
      return
    }
    if (success) {
      if (faceState === "scanning") {
        faceScanSucceeded()
        return
      }
      authenticatingPassword = false
      finishUnlock()
    } else {
      authenticatingPassword = false
      faceScanMissed()
      if (hadPassword) handlePasswordFailure()
    }
  }

  function handlePasswordFailure() {
    if (!lockRequested) return

    authenticatingPassword = false
    enteredPassword = ""
    pendingPassword = ""
    failedAttempts += 1
    failureMessage = I18n.t("lock.authenticationFailed").arg(I18n.formatNumber(failedAttempts))
    runWake()
  }

  function startFingerprint() {
    if (!lockRequested || !sessionLock.secure || !fingerprintConfigured || fingerprintPaused) return
    if (fingerprintPam.active || fingerprintAuthenticating) return

    fingerprintAuthenticating = true
    fingerprintAttemptReachedDevice = false
    fingerprintAttemptFastError = false
    fingerprintAttemptPromptedAtMs = 0
    if (!fingerprintPam.start()) {
      // Pace a failed start while checking whether its PAM configuration was
      // removed; a definitive "no" stops retries and hides the indicator.
      settleFingerprintAttempt()
      refreshFingerprintStatus()
      return
    }
    // Bound claims that never prompt; a normal verify waits for a finger
    // under pam_fprintd's own timeout after reaching the reader.
    fingerprintReachTimer.restart()
  }

  // A prompt proves the claim landed, so stop waiting for reachability.
  function noteFingerprintReachedDevice() {
    if (fingerprintAttemptReachedDevice) return
    fingerprintAttemptReachedDevice = true
    fingerprintAttemptPromptedAtMs = Date.now()
    fingerprintReachTimer.stop()
  }

  // abort() gives no completion signal; settle the attempt here.
  function timeoutFingerprintReach() {
    logEvent("fingerprint-reach-timeout")
    if (fingerprintPam.active) fingerprintPam.abort()
    settleFingerprintAttempt()
  }

  // onError and onCompleted can both fire; settle each attempt once.
  function settleFingerprintAttempt(deviceError) {
    if (!fingerprintAuthenticating) return
    fingerprintAuthenticating = false
    fingerprintReachTimer.stop()
    if (!lockRequested || !fingerprintConfigured) return

    // An error can arrive before the sleep watcher notices the wall-clock gap.
    var now = Date.now()
    fingerprintAttemptFastError = !!deviceError && fingerprintAttemptReachedDevice && now - fingerprintAttemptPromptedAtMs < FingerprintModel.FAST_ERROR_MS
    var usableAttempt = fingerprintAttemptReachedDevice && !fingerprintAttemptFastError
    if (!usableAttempt && fingerprintSleepWatch.running
        && FingerprintModel.spannedSleep(now - fingerprintSleepWatch.lastTickMs, fingerprintSleepWatch.interval)) {
      noteFingerprintResumed()
    }

    // Reached attempts are the steady state (one per swipe window), so only
    // the misses and the recovery from them leave a trace.
    var previousStreak = fingerprintUnreachedStreak
    var inGrace = FingerprintModel.inResumeGrace(now, fingerprintResumedAtMs)
    fingerprintUnreachedStreak = FingerprintModel.nextStreak(previousStreak, usableAttempt, inGrace)
    if (!usableAttempt) {
      var crossed = !FingerprintModel.isUnavailable(previousStreak) && FingerprintModel.isUnavailable(fingerprintUnreachedStreak)
      logEvent((crossed ? "fingerprint-unavailable" : "fingerprint-unreached") + ": streak=" + fingerprintUnreachedStreak)
    } else if (previousStreak > 0) {
      logEvent("fingerprint-recovered: streak=" + previousStreak)
    }
    fingerprintLastSettleMs = now
    armFingerprintRetry(FingerprintModel.retryDelayMs(fingerprintUnreachedStreak))
  }

  function handleFingerprintFinished(result) {
    if (result === PamResult.Success && lockRequested) {
      // A match after a run of misses is the recovery too; the unlock resets
      // the streak without settling, so log it here or it leaves no trace.
      if (fingerprintUnreachedStreak > 0) logEvent("fingerprint-recovered: streak=" + fingerprintUnreachedStreak)
      finishUnlock()
    } else {
      settleFingerprintAttempt(result === PamResult.Error)
    }
  }

  WlSessionLock {
    id: sessionLock

    locked: false

    onSecureStateChanged: {
      root.logEvent("secure=" + secure)
      if (secure) {
        root.pendingSessionLock = false
        sessionLockStabilizeTimer.stop()
        pendingSessionLockTimer.stop()
        root.startFingerprint()
        if (root.faceAutoStartArmed) {
          root.faceAutoStartArmed = false
          faceAutoStartTimer.restart()
        }
      } else {
        root.displayFrameRendered = false
      }
      root.syncFaceLockState(false)
      root.syncFaceDisplayReady(false)
    }

    onLockStateChanged: {
      root.logEvent("session-locked=" + locked)

      if (locked) {
        root.pendingSessionLock = false
        sessionLockStabilizeTimer.stop()
        pendingSessionLockTimer.stop()
      }

      if (!locked && root.lockRequested) {
        root.lockRequested = false
        root.pendingSessionLock = false
        root.displayFrameRendered = false
        sessionLockStabilizeTimer.stop()
        pendingSessionLockTimer.stop()
        root.resetAuthenticationState()
        root.runWake()
      }
      root.syncFaceLockState(false)
      root.syncFaceDisplayReady(false)
    }

    WlSessionLockSurface {
      id: lockSurface
      // Right-to-left languages read this window mirrored.
      Binding { target: lockSurface.contentItem; property: "LayoutMirroring.enabled"; value: Commons.I18n.rightToLeft }
      Binding { target: lockSurface.contentItem; property: "LayoutMirroring.childrenInherit"; value: true }

      color: Commons.Color.background

      LockView {
        id: lockView
        anchors.fill: parent
        backgroundPath: root.backgroundPath
        videoPosterPath: root.videoPosterPath
        backgroundVersion: root.backgroundVersion
        userName: root.userName
        weatherEnabled: root.weatherEnabled
        activateOnAnyInput: root.activateOnAnyInput
        fingerprintConfigured: root.fingerprintConfigured || root.fingerprintUnavailable
        fingerprintUnavailable: root.fingerprintUnavailable
        authenticatingPassword: root.authenticatingPassword
        failureMessage: root.failureMessage
        failedAttempts: root.failedAttempts
        inputEnabled: root.lockRequested
        loadBackground: root.locked
        passwordText: root.enteredPassword
        faceState: root.faceState
        faceDetail: root.faceDetail
        faceScanStarting: root.faceScanStarting
        faceUnlockAvailable: root.faceUnlockAvailable
        facePasswordPrompt: root.facePasswordPrompt
        faceDropStyle: root.faceDropStyle
        faceStyle: root.faceStyle
        flashChallenge: root.activeFlashChallenge
        awaitingFrameAck: root.currentlyLocked() && sessionLock.secure && root.hasRealScreen() && !root.faceDisplayBlanked && !root.displayFrameRendered
        onPasswordTextEdited: function(password) { root.enteredPassword = password }
        onSubmitPassword: function(password) { root.submitPassword(password) }
        onFaceScanRequested: {
          root.faceLastFailureAtMs = 0
          root.runWake()
          root.startFaceScan()
        }
        onFlashStepRendered: function(challengeId, stepIdx) {
          root.sendFaceFlashAck(challengeId, stepIdx)
        }
        onFramePresented: {
          if (root.currentlyLocked() && sessionLock.secure && root.hasRealScreen() && !root.faceDisplayBlanked && !root.displayFrameRendered) {
            root.displayFrameRendered = true
            root.syncFaceDisplayReady(false)
          }
        }
        onClearFailureRequested: root.failureMessage = ""
        onWakeRequested: root.runWake()
      }

    }
  }

  PanelWindow {
    id: previewWindow
    // Right-to-left languages read this window mirrored.
    Binding { target: previewWindow.contentItem; property: "LayoutMirroring.enabled"; value: Commons.I18n.rightToLeft }
    Binding { target: previewWindow.contentItem; property: "LayoutMirroring.childrenInherit"; value: true }

    visible: root.previewVisible
    anchors { top: true; bottom: true; left: true; right: true }
    color: "transparent"
    WlrLayershell.namespace: "omarchy-lock-preview"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.Exclusive
    exclusionMode: ExclusionMode.Ignore

    LockView {
      anchors.fill: parent
      backgroundPath: root.backgroundPath
      videoPosterPath: root.videoPosterPath
      backgroundVersion: root.backgroundVersion
      userName: root.userName
      // The preview stays local: it never fetches weather.
      weatherEnabled: false
      activateOnAnyInput: root.activateOnAnyInput
      fingerprintConfigured: root.fingerprintConfigured || root.fingerprintUnavailable
      fingerprintUnavailable: root.fingerprintUnavailable
      authenticatingPassword: false
      failureMessage: ""
      failedAttempts: 0
      inputEnabled: false
      loadBackground: root.previewVisible
      passwordText: ""
      faceState: root.faceState
      faceDetail: root.faceDetail
      faceUnlockAvailable: root.faceUnlockAvailable || root.faceState !== "hidden"
      facePasswordPrompt: root.facePasswordPrompt
      faceDropStyle: root.faceDropStyle
      faceStyle: root.faceStyle
    }

    MouseArea {
      anchors.fill: parent
      acceptedButtons: Qt.LeftButton | Qt.RightButton
      onClicked: {
        root.previewVisible = false
        if (!root.lockRequested) root.faceState = "hidden"
      }
    }
  }

  PamContext {
    id: passwordPam
    config: "omarchy-lock-password"
    user: root.userName

    onResponseRequiredChanged: root.handlePamMessage()
    onPamMessage: root.handlePamMessage()

    onCompleted: function(result) {
      root.settlePasswordAttempt(result === PamResult.Success)
    }

    onError: function(error) {
      root.settlePasswordAttempt(false)
    }
  }

  Timer {
    id: faceUnlockTimer
    interval: root.faceStyle === "top" ? 110 : 50
    repeat: false
    onTriggered: {
      root.authenticatingPassword = false
      root.faceUnlockPending = false
      if (!root.lockRequested) {
        root.clearFace()
        return
      }
      root.finishUnlock()
    }
  }

  Timer {
    id: faceSuccessTimer
    repeat: false
    onTriggered: if (root.lockRequested && root.faceState === "scanning") root.showFaceSuccess()
  }

  Timer {
    id: faceHideTimer
    interval: 1000
    repeat: false
    onTriggered: if (root.faceState === "failure") root.faceState = "hidden"
  }

  Timer {
    id: faceScanStartDelayTimer
    interval: FaceUnlockModel.SILENT_SCAN_DELAY_MS
    repeat: false
    onTriggered: {
      if (root.lockRequested && root.faceUnlockAvailable && passwordPam.active
          && !passwordPam.responseRequired && root.pendingPassword.length === 0 && root.faceState !== "scanning") {
        root.beginFaceScan()
      }
    }
  }

  Timer {
    id: faceDetailDelayTimer
    interval: 550
    repeat: false
    onTriggered: {
      if (root.faceState === "scanning" && root.pendingFaceDetail.length > 0) {
        root.faceDetail = root.pendingFaceDetail
      }
    }
  }

  Timer {
    id: faceAutoStartTimer
    interval: 10
    repeat: false
    onTriggered: {
      if (!root.lockRequested || !root.faceUnlockAvailable || !root.faceAutoStart
          || root.enteredPassword.length > 0 || root.authenticatingPassword
          || root.faceUnlockPending || root.faceInFailureCooldown()) return
      root.startFaceScan()
    }
  }

  Timer {
    id: faceLidAutoStartTimer
    interval: 400
    repeat: false
    onTriggered: {
      if (!root.lockRequested || !root.faceUnlockAvailable || !root.faceAutoStartOnLidOpen
          || root.enteredPassword.length > 0 || root.authenticatingPassword
          || root.faceUnlockPending || root.faceInFailureCooldown()) return
      root.startFaceScan()
    }
  }

  Socket {
    id: faceUiSocket
    path: root.faceUiSocketPath
    parser: SplitParser {
      splitMarker: "\n"
      onRead: function(line) { root.handleFaceUiLine(line) }
    }
    onConnectionStateChanged: {
      if (connected) {
        root.faceUiSubscribed = true
        root.faceUiLastLockState = null
        root.faceUiLastDisplayReady = null
        root.sendFaceUiCommand("subscribe", { user: root.userName })
        root.syncFaceLockState(true)
        root.syncFaceDisplayReady(true)
      } else {
        root.faceUiSubscribed = false
        root.faceUiLastLockState = null
        root.faceUiLastDisplayReady = null
        root.activeFlashChallenge = null
      }
    }
  }

  Timer {
    id: faceUiReconnectTimer
    interval: root.currentlyLocked() ? 500 : 2500
    repeat: true
    running: root.faceUnlockAvailable && !faceUiSocket.connected
    onTriggered: faceUiSocket.connected = true
  }

  PamContext {
    id: fingerprintPam
    config: "omarchy-lock-fingerprint"
    user: root.userName

    onPamMessage: {
      if (!messageIsError) root.noteFingerprintReachedDevice()
    }

    onCompleted: function(result) {
      root.handleFingerprintFinished(result)
    }

    onError: function(error) {
      root.settleFingerprintAttempt(true)
    }
  }

  // The lock only starts decoding its wallpaper once locked, and a machine
  // suspending right after locking froze that decode partway: waking showed
  // the password field on a bare background, then the wallpaper popped in.
  // Keep each screen's lock wallpaper decoded in the image cache ahead of
  // time, as the lock view requests it (same URL, the screen's logical size,
  // PreserveAspectCrop), so the lock draws it on its first frame.
  readonly property string lockWallpaperPath: videoBackground ? videoPosterPath : backgroundPath
  readonly property string lockWallpaperUrl: lockWallpaperPath && !Util.isVideoPath(lockWallpaperPath)
    ? Util.fileUrl(lockWallpaperPath) + (backgroundVersion ? "?v=" + backgroundVersion : "")
    : ""

  Variants {
    model: Quickshell.screens

    Image {
      required property var modelData
      visible: false
      source: root.lockWallpaperUrl
      sourceSize.width: modelData.width
      sourceSize.height: modelData.height
      fillMode: Image.PreserveAspectCrop
      asynchronous: true
      cache: true
    }
  }

  Timer {
    id: fingerprintRetryTimer
    interval: FingerprintModel.MATCH_RETRY_MS
    repeat: false
    onTriggered: root.startFingerprint()
  }

  // Detect resume both during an active attempt and during backoff.
  Timer {
    id: fingerprintSleepWatch
    interval: 1000
    repeat: true
    running: root.lockRequested && root.fingerprintConfigured && (!root.fingerprintPaused || root.fingerprintAuthenticating)
    property double lastTickMs: 0
    onRunningChanged: lastTickMs = Date.now()
    onTriggered: {
      var now = Date.now()
      var slept = FingerprintModel.spannedSleep(now - lastTickMs, interval)
      lastTickMs = now
      if (slept) root.restartFingerprintAfterSleep()
    }
  }

  // Timers stand still through a suspend, so the first tick after a resume
  // sees the wall clock jump. Runs only for the seconds after a lock request
  // that a suspend can take to begin.
  Timer {
    id: fingerprintResumeTimer
    interval: 1000
    repeat: true
    property int ticksLeft: 0
    property double lastTickMs: 0
    onTriggered: {
      var now = Date.now()
      var slept = FingerprintModel.spannedSleep(now - lastTickMs, interval)
      lastTickMs = now
      if (slept && root.lockRequested && root.fingerprintPaused) {
        stop()
        root.fingerprintSleptWhilePaused = true
        // A panel blanked before the sleep stays dark through the resume, and
        // opening the lid is no input that would light it.
        root.runWake(idleBlankTimer.resumeMs)
        root.triggerLidOpenFaceScan()
      } else if (slept || !root.fingerprintPaused || --ticksLeft <= 0) {
        stop()
      }
    }
  }

  Timer {
    id: fingerprintReachTimer
    interval: FingerprintModel.REACH_TIMEOUT_MS
    repeat: false
    onTriggered: root.timeoutFingerprintReach()
  }

  Process {
    id: readlinkProc
    command: ["bash", "-c", "path=$(readlink -f -- \"$1\") && printf '%s\\n%s\\n' \"$path\" \"$(stat -Lc %Y:%s -- \"$path\" 2>/dev/null)\"", "_", root.currentBackgroundLink]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        var lines = String(text || "").split("\n")
        var next = String(lines[0] || "").trim()
        var signature = String(lines[1] || "").trim()
        if (next !== root.backgroundPath) {
          root.videoPosterPath = ""
          root.backgroundPath = next
          root.backgroundSignature = signature
          root.backgroundVersion += 1
        } else if (signature !== root.backgroundSignature) {
          root.backgroundSignature = signature
          root.backgroundVersion += 1
        }
        root.refreshPoster()
      }
    }
  }

  Process {
    id: posterProc
    property string sourcePath: ""
    command: ["bash", Quickshell.env("OMARCHY_PATH") + "/shell/plugins/lock/poster.sh", sourcePath]
    stdout: StdioCollector { id: posterOutput; waitForEnd: true }
    onExited: function(exitCode) {
      if (sourcePath !== root.backgroundPath) {
        root.refreshPoster()
      } else {
        root.videoPosterPath = exitCode === 0 ? String(posterOutput.text || "").trim() : ""
      }
    }
  }

  // Keep fprintd errors distinguishable from an explicit empty enrollment.
  Process {
    id: fingerprintCheckProc
    command: ["bash", "-c", "if [[ -f /etc/pam.d/omarchy-lock-fingerprint ]] && command -v fprintd-list >/dev/null 2>&1; then LC_ALL=C fprintd-list \"$USER\" 2>&1; else echo no; fi"]
    stdout: StdioCollector { id: fingerprintCheckStdout; waitForEnd: true }
    onExited: root.applyFingerprintProbe(fingerprintCheckStdout.text)
  }

  // Retries a probe that could not reach fprintd, paced like the attempt
  // retries so a daemon that stays unreachable is asked about ever less often.
  Timer {
    id: fingerprintRecheckTimer
    interval: FingerprintModel.ERROR_RETRY_BASE_MS
    repeat: false
    onTriggered: root.refreshFingerprintStatus()
  }

  Process {
    id: strandedLockCheckProc
    // $PPID is this shell: a crash re-execs in place, so its pid is the one to skip.
    command: ["bash", "-c", "omarchy-hyprland-session-lock-stranded \"$PPID\""]
    onExited: function(exitCode) {
      // No output to read the lock off yet.
      if (exitCode === 2) return

      root.strandedLockResolved = true

      // A lock taken while this was in flight is this shell's own.
      root.strandedLock = exitCode === 0 && !root.currentlyLocked()
      root.recoverStrandedLock()
    }
  }

  Process {
    id: wakeProcess
    command: ["bash", "-c", "omarchy-system-wake"]
  }

  Process {
    id: blankProcess
    command: ["bash", "-c", "omarchy-brightness-keyboard off; omarchy-brightness-display off"]
  }

  // Unplugged while locked: start the blank countdown again.
  Connections {
    target: UPower
    function onOnBatteryChanged() {
      if (root.keepScreenOnAC && UPower.onBattery && root.lockRequested) root.armBlankTimer()
    }
  }

  Timer {
    id: idleBlankTimer
    readonly property int idleMs: 5000
    // A resume reaches this as soon as the kernel thaws, seconds before the
    // panel lights (on NVIDIA it waits out a VT switch and a modeset), so the
    // idle run-up blanked the lock just as it appeared.
    readonly property int resumeMs: 15000
    interval: idleMs
    repeat: false
    property double armedAt: 0
    onTriggered: {
      // A countdown frozen by suspend fires right after resume, which would
      // blank the freshly woken unlock screen under the user. Wall-clock time
      // exposes the gap: take a fresh run-up instead of blanking.
      if (Date.now() - armedAt > interval + 2000) {
        root.armBlankTimer(resumeMs)
        return
      }
      // Only a password check in flight should hold the display up. The
      // fingerprint PAM stays armed for the whole lock, so gating on
      // `authenticating` here would keep the panel lit until unlock.
      if (root.lockRequested && !root.authenticatingPassword) root.runBlank()
    }
  }

  Timer {
    id: sessionLockStabilizeTimer
    interval: 500
    repeat: false
    onTriggered: root.requestSessionLock()
  }

  Timer {
    id: pendingSessionLockTimer
    interval: 100
    repeat: true
    onTriggered: root.requestSessionLock()
  }

  Timer {
    id: strandedLockRetryTimer
    interval: 500
    repeat: true
    // Covers the compositor settling; screens coming back re-arm it.
    readonly property int budget: 20
    property int remaining: 20
    running: !root.strandedLockResolved && remaining > 0

    function rearm() {
      if (!root.strandedLockResolved) remaining = budget
    }

    onTriggered: {
      remaining -= 1
      root.checkStrandedLock()
    }
  }

  Connections {
    target: Quickshell
    function onScreensChanged() {
      var screens = root.realScreenCount()
      if (screens > root.knownScreenCount) {
        root.resumeFingerprint()
        if (root.lockRequested) root.armBlankTimer()
      }
      root.knownScreenCount = screens
      root.requestSessionLock()

      // A monitor still coming up has no workspace, so cannot answer yet.
      strandedLockRetryTimer.rearm()
      root.checkStrandedLock()
    }
  }

  onAuthenticatingPasswordChanged: {
    if (!lockRequested) return
    if (authenticatingPassword) idleBlankTimer.stop()
    else armBlankTimer()
  }

  onDisplayReadyForFlashChanged: syncFaceDisplayReady(false)
  onFaceUnlockAvailableChanged: {
    if (faceUnlockAvailable && !faceUiSocket.connected) faceUiSocket.connected = true
  }

  FileView {
    path: "/etc/pam.d/omarchy-lock-password"
    watchChanges: true
    printErrors: false
    onLoaded: {
      root.passwordPamText = text()
      root.passwordPamConfigured = true
    }
    onLoadFailed: {
      root.passwordPamText = ""
      root.passwordPamConfigured = false
    }
    onFileChanged: reload()
  }

  // No lock before PAM is known good. An answer from before then may be stale --
  // the failsafe can be cleared from a TTY -- so re-ask rather than act on it.
  onPasswordPamConfiguredChanged: {
    if (!passwordPamConfigured) return

    strandedLock = false
    strandedLockResolved = false
    strandedLockRetryTimer.rearm()
    checkStrandedLock()
  }

  Component.onCompleted: {
    knownScreenCount = realScreenCount()
    refreshBackground()
    refreshFingerprintStatus()
    checkStrandedLock()
    if (faceUnlockAvailable) faceUiSocket.connected = true
  }

  ShellIpc {
    target: "lock"

    function lock(): string {
      if (!root.passwordPamConfigured) return "missing-pam"
      // omarchy-system-sleep-lock asks for the lock before every suspend.
      if (root.currentlyLocked()) root.noteSleepRequested()
      if (!root.currentlyLocked() && !root.beginLock()) return "failed"
      return "ok"
    }

    function isLocked(): string {
      return root.currentlyLocked() ? "true" : "false"
    }

    function wake(): string {
      if (!root.currentlyLocked()) return "unlocked"
      root.runWake()
      root.triggerLidOpenFaceScan()
      return "ok"
    }

    function status(): string {
      return JSON.stringify({
        locked: root.currentlyLocked(),
        requested: root.lockRequested,
        pending: root.pendingSessionLock,
        sessionLocked: sessionLock.locked,
        secure: sessionLock.secure,
        realScreens: root.realScreenCount(),
        passwordPam: root.passwordPamConfigured,
        fingerprint: root.fingerprintConfigured,
        fingerprintUnavailable: root.fingerprintUnavailable,
        faceAvailable: root.faceUnlockAvailable,
        faceEngine: root.faceEngine,
        faceAutoStart: root.faceAutoStart,
        faceDropStyle: root.faceDropStyle,
        faceState: root.faceState,
        faceDetail: root.faceDetail,
        authenticating: root.authenticating,
        lastEvent: root.lastEvent,
        lastEventAt: root.lastEventAt
      })
    }

    function preview(): string {
      root.refreshBackground()
      root.refreshFingerprintStatus()
      root.previewVisible = true
      return "ok"
    }

    function hidePreview(): string {
      root.previewVisible = false
      if (!root.lockRequested) root.faceState = "hidden"
      return "ok"
    }

    function previewFace(phase: string): string {
      var next = String(phase || "hidden")
      if (["hidden", "scanning", "success", "failure"].indexOf(next) < 0) return "unknown phase"
      root.refreshBackground()
      root.refreshFingerprintStatus()
      root.previewVisible = true
      if (next === "scanning" && root.faceState === "scanning") {
        root.faceState = "hidden"
        Qt.callLater(function() { root.faceState = "scanning" })
      } else {
        root.faceState = next
      }
      return "ok"
    }

    function faceAutoStart(state: string): string {
      var next = String(state || "").toLowerCase()
      if (next === "on" || next === "true") {
        root.faceAutoStartOverrideSet = true
        root.faceAutoStartOverride = true
      } else if (next === "off" || next === "false") {
        root.faceAutoStartOverrideSet = true
        root.faceAutoStartOverride = false
      } else {
        return "usage: faceAutoStart on|off"
      }
      return root.faceAutoStart ? "on" : "off"
    }

    function faceDropStyle(style: string): string {
      var next = String(style || "").toLowerCase()
      if (next !== "subtle" && next !== "top") return "usage: faceDropStyle subtle|top"
      root.faceDropStyleOverride = next
      return root.faceDropStyle
    }
  }
}
