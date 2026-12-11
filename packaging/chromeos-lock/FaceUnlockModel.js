// Engine-agnostic PAM helpers for face-unlock modules wired ahead of pam_unix
// in /etc/pam.d/omarchy-lock-password (FaceUnlock, Glance, Howdy, pam_face*, or custom).

var SILENT_SCAN_DELAY_MS = 120
var FACEUNLOCK_INFO_MESSAGE = "Miru: look at the camera"

var KNOWN_PAM_PATTERNS = [
  /pam_miru\.so\b/i,
  /pam_faceunlock\.so\b/i,
  /pam_glance\.so\b/i,
  /pam_howdy\.so\b/i,
  /howdy\/pam\.py\b/i,
  /pam_face[a-z0-9_-]*\.so\b/i,
  /pam_(?:linux_)?hello\.so\b/i
]

function escapeRegExp(text) {
  return String(text || "").replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

// Inspect active `auth` lines before pam_unix.so. Commented lines are ignored,
// and an optional customModule string (or list of strings) from shell.json lets
// any other PAM face module opt in without editing plugin code.
function detectPamFaceModule(pamText, customModule) {
  var lines = String(pamText || "").split(/\r?\n/)
  var extra = []
  if (Array.isArray(customModule)) {
    for (var k = 0; k < customModule.length; k++) {
      var item = String(customModule[k] || "").trim()
      if (item.length > 0) extra.push(item)
    }
  } else {
    var single = String(customModule || "").trim()
    if (single.length > 0) extra.push(single)
  }

  for (var i = 0; i < lines.length; i++) {
    var line = lines[i].replace(/#.*/, "").trim()
    if (line.length === 0) continue
    if (!/^-?auth\s+/i.test(line)) continue
    if (/\bpam_unix\.so\b/i.test(line)) break

    for (var e = 0; e < extra.length; e++) {
      var re = new RegExp(escapeRegExp(extra[e]), "i")
      if (re.test(line)) return extra[e]
    }
    for (var p = 0; p < KNOWN_PAM_PATTERNS.length; p++) {
      var m = line.match(KNOWN_PAM_PATTERNS[p])
      if (m) return m[0]
    }
  }
  return ""
}

// Any non-error info message sent before PAM requests a password comes from
// the pre-password face module ("FaceUnlock: look at the camera", Glance, Howdy, etc.).
// Silent modules that emit no info text are handled by SILENT_SCAN_DELAY_MS while PAM stays busy.
function isFaceInfoMessage(message, responseRequired, isError) {
  if (responseRequired || isError) return false
  var trimmed = String(message || "").trim()
  if (trimmed.length === 0) return false
  if (trimmed === FACEUNLOCK_INFO_MESSAGE) return true
  return true
}

function isFaceUnlockInfoMessage(message, responseRequired, isError) {
  if (responseRequired || isError) return false
  var trimmed = String(message || "").trim()
  return trimmed.indexOf("Miru:") === 0 || trimmed.indexOf("FaceUnlock:") === 0
}

function parseUiEvent(rawLine) {
  var text = String(rawLine || "").trim()
  if (text.length === 0) return null
  try {
    var parsed = JSON.parse(text)
    if (parsed && typeof parsed === "object") return parsed
  } catch (e) {
    return null
  }
  return null
}

function faceDetailCaption(detail) {
  var d = String(detail || "")
  if (d === "eyes_closed") return "Open your eyes"
  if (d === "look_at_screen") return "Look at the camera"
  return ""
}

if (typeof module !== "undefined") {
  module.exports = {
    SILENT_SCAN_DELAY_MS: SILENT_SCAN_DELAY_MS,
    FACEUNLOCK_INFO_MESSAGE: FACEUNLOCK_INFO_MESSAGE,
    KNOWN_PAM_PATTERNS: KNOWN_PAM_PATTERNS,
    detectPamFaceModule: detectPamFaceModule,
    isFaceInfoMessage: isFaceInfoMessage,
    isFaceUnlockInfoMessage: isFaceUnlockInfoMessage,
    parseUiEvent: parseUiEvent,
    faceDetailCaption: faceDetailCaption
  }
}
