import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ApplicationWindow {
    id: win

    width: 440
    height: 600
    minimumWidth: 440
    maximumWidth: 440
    minimumHeight: 600
    maximumHeight: 600
    visible: true
    title: "Miru — Face Unlock"
    color: omarchyTheme.background

    readonly property string stage: enrollBridge.stage
    readonly property bool isLiveCamera: stage === "connecting"
                                         || stage === "positioning"
                                         || stage === "scanning"
                                         || stage === "complete"

    onClosing: function(close) {
        if (stage !== "complete") {
            enrollBridge.cancel()
        }
    }

    Shortcut {
        sequences: [StandardKey.Cancel]
        onActivated: {
            enrollBridge.cancel()
            Qt.quit()
        }
    }

    Shortcut {
        sequences: [StandardKey.Copy]
        enabled: win.stage === "error" && errTxt.selectedText.length === 0
        onActivated: {
            enrollBridge.copyToClipboard(enrollBridge.errorText)
            errorCard.copied = true
            copiedResetTimer.restart()
        }
    }

    Shortcut {
        sequences: ["Return", "Enter", "Space"]
        onActivated: {
            if (stage === "welcome" || stage === "error") {
                enrollBridge.start()
            } else if (stage === "complete") {
                Qt.quit()
            }
        }
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.leftMargin: 32
        anchors.rightMargin: 32
        anchors.topMargin: 28
        anchors.bottomMargin: 26
        spacing: 0

        // Top-left minimal outline padlock + Linux/Pixel left-aligned header
        ColumnLayout {
            Layout.fillWidth: true
            spacing: 14

            RowLayout {
                Layout.fillWidth: true
                spacing: 10

                // Minimal Pixel-style outline padlock icon (unlocks cleanly on complete)
                Canvas {
                    id: padlockIcon
                    width: 28
                    height: 30
                    property bool unlocked: win.stage === "complete"
                    property color strokeCol: win.stage === "error"
                        ? omarchyTheme.danger
                        : (unlocked ? omarchyTheme.accentBright : omarchyTheme.accent)

                    onUnlockedChanged: requestPaint()
                    onStrokeColChanged: requestPaint()

                    onPaint: {
                        var ctx = getContext("2d")
                        ctx.reset()
                        ctx.strokeStyle = strokeCol
                        ctx.fillStyle = strokeCol
                        ctx.lineWidth = 2.2
                        ctx.lineCap = "round"
                        ctx.lineJoin = "round"

                        // Shackle
                        ctx.beginPath()
                        if (unlocked) {
                            ctx.arc(14, 10, 5.5, Math.PI, 0.0, false)
                            ctx.moveTo(8.5, 10)
                            ctx.lineTo(8.5, 13.5)
                        } else {
                            ctx.moveTo(8.5, 13.5)
                            ctx.lineTo(8.5, 9.5)
                            ctx.arc(14, 9.5, 5.5, Math.PI, 0.0, false)
                            ctx.lineTo(19.5, 13.5)
                        }
                        ctx.stroke()

                        // Rounded body
                        var x = 4.5, y = 13.5, w = 19, h = 14, r = 3.2
                        ctx.beginPath()
                        ctx.moveTo(x + r, y)
                        ctx.lineTo(x + w - r, y)
                        ctx.quadraticCurveTo(x + w, y, x + w, y + r)
                        ctx.lineTo(x + w, y + h - r)
                        ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h)
                        ctx.lineTo(x + r, y + h)
                        ctx.quadraticCurveTo(x, y + h, x, y + h - r)
                        ctx.lineTo(x, y + r)
                        ctx.quadraticCurveTo(x, y, x + r, y)
                        ctx.closePath()
                        ctx.stroke()

                        // Keyhole dot
                        ctx.beginPath()
                        ctx.arc(14, 20.5, 1.7, 0, Math.PI * 2)
                        ctx.fill()
                    }
                }

                Item { Layout.fillWidth: true }

                // Subtle Linux monospace status tag
                Text {
                    visible: win.stage === "scanning"
                    text: enrollBridge.sectorsFilled + " / " + enrollBridge.sectorsCount
                    color: omarchyTheme.muted
                    font.family: "monospace"
                    font.pixelSize: 12
                }
            }

            // Large left-aligned Pixel-style headline
            Text {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                color: omarchyTheme.brightForeground
                font.pixelSize: 26
                font.weight: Font.Normal
                text: {
                    switch (win.stage) {
                    case "welcome": return "Set up Miru"
                    case "connecting": return "Opening camera…"
                    case "positioning": return enrollBridge.hint
                    case "scanning": return pixelRing.targetInstruction
                    case "complete": return "Miru is ready"
                    case "error": return "Enrollment interrupted"
                    default: return "Set up Miru"
                    }
                }
            }

            // Concise contextual subtitle
            Text {
                Layout.fillWidth: true
                wrapMode: Text.WordWrap
                color: omarchyTheme.foreground
                font.pixelSize: 14
                lineHeight: 1.4
                text: {
                    switch (win.stage) {
                    case "welcome":
                        return "Enroll your face locally for quick lock-screen unlock. Everything runs offline on your hardware."
                    case "connecting":
                        return "Approve the system authentication prompt to access the camera."
                    case "positioning":
                        return "Look straight at your webcam so we can calibrate your neutral angle."
                    case "scanning":
                        return "Follow the arrow around the ring, or roll your head slowly in a circle."
                    case "complete":
                        return "Your encrypted template is saved for " + enrollBridge.userName + " (" + enrollBridge.capturesKept + " angles)."
                    case "error":
                        return "Review or copy the error details below, then try again."
                    default:
                        return ""
                    }
                }
            }
        }

        // Main center area: Omarchy info card (welcome) OR PixelRing (live) OR Error card
        Item {
            id: centerArea
            Layout.fillWidth: true
            Layout.fillHeight: true

            // Linux / Omarchy transparent local-setup card on initial screen
            Rectangle {
                visible: win.stage === "welcome"
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                height: infoCol.implicitHeight + 32
                radius: 10
                color: omarchyTheme.surface
                border.color: omarchyTheme.border
                border.width: 1

                ColumnLayout {
                    id: infoCol
                    anchors.fill: parent
                    anchors.margins: 18
                    spacing: 14

                    Repeater {
                        model: [
                            { k: "USER", v: enrollBridge.userName },
                            { k: "STORAGE", v: "ChaCha20-Poly1305 · root-only" },
                            { k: "LIVENESS", v: "4-model local PAD · zero cloud" },
                            { k: "CAMERA", v: "Hardware-pinned · LED off on idle" }
                        ]

                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 12

                            Text {
                                Layout.preferredWidth: 82
                                text: modelData.k
                                color: omarchyTheme.muted
                                font.family: "monospace"
                                font.pixelSize: 11
                                font.weight: Font.DemiBold
                            }

                            Text {
                                Layout.fillWidth: true
                                text: modelData.v
                                color: omarchyTheme.brightForeground
                                font.pixelSize: 13
                                elide: Text.ElideRight
                            }
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        height: 1
                        color: omarchyTheme.border
                    }

                    Text {
                        Layout.fillWidth: true
                        wrapMode: Text.WordWrap
                        text: "No camera frames are ever written to disk. Password and fingerprint remain active as fallback."
                        color: omarchyTheme.muted
                        font.pixelSize: 12
                        lineHeight: 1.35
                    }
                }
            }

            // Pixel-style circular camera + dense radial hatch tick ring + orbiting triangle
            PixelRing {
                id: pixelRing
                visible: win.isLiveCamera
                anchors.centerIn: parent
                stage: win.stage
                faceDetected: enrollBridge.faceDetected
                angleDeg: enrollBridge.angleDeg
                radius: enrollBridge.radius
                sectorsMask: enrollBridge.sectorsMask
                sectorsCount: enrollBridge.sectorsCount
                frameImage: enrollBridge.currentFrame
                accentColor: omarchyTheme.accent
                accentBright: omarchyTheme.accentBright
                trackColor: omarchyTheme.border
                surfaceColor: omarchyTheme.surface
                dangerColor: omarchyTheme.danger
            }

            // Clean selectable & copyable error details box
            Rectangle {
                id: errorCard
                visible: win.stage === "error"
                anchors.left: parent.left
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                height: Math.min(errorCardCol.implicitHeight + 28, Math.max(120, centerArea.height - 20))
                radius: 10
                color: omarchyTheme.surface
                border.color: omarchyTheme.danger
                border.width: 1

                property bool copied: false

                Timer {
                    id: copiedResetTimer
                    interval: 1500
                    onTriggered: errorCard.copied = false
                }

                Connections {
                    target: enrollBridge
                    function onStateChanged() {
                        if (win.stage !== "error") {
                            errorCard.copied = false
                            copiedResetTimer.stop()
                        }
                    }
                }

                ColumnLayout {
                    id: errorCardCol
                    anchors.fill: parent
                    anchors.margins: 14
                    spacing: 10

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        Text {
                            text: "ERROR DETAILS"
                            color: omarchyTheme.muted
                            font.family: "monospace"
                            font.pixelSize: 11
                            font.weight: Font.DemiBold
                        }

                        Item { Layout.fillWidth: true }

                        Button {
                            id: copyErrBtn
                            implicitHeight: 26
                            leftPadding: 10
                            rightPadding: 10
                            text: errorCard.copied ? "Copied" : "Copy"
                            onClicked: {
                                enrollBridge.copyToClipboard(enrollBridge.errorText)
                                errorCard.copied = true
                                copiedResetTimer.restart()
                            }

                            contentItem: Text {
                                text: copyErrBtn.text
                                color: errorCard.copied
                                       ? omarchyTheme.accentBright
                                       : (copyErrBtn.hovered ? omarchyTheme.brightForeground : omarchyTheme.foreground)
                                font.family: "monospace"
                                font.pixelSize: 11
                                font.weight: Font.Medium
                                horizontalAlignment: Text.AlignHCenter
                                verticalAlignment: Text.AlignVCenter
                            }

                            background: Rectangle {
                                radius: 6
                                color: copyErrBtn.hovered ? omarchyTheme.background : "transparent"
                                border.color: errorCard.copied ? omarchyTheme.accent : omarchyTheme.border
                                border.width: 1
                            }
                        }
                    }

                    Rectangle {
                        Layout.fillWidth: true
                        height: 1
                        color: omarchyTheme.border
                    }

                    Flickable {
                        id: errFlick
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        implicitHeight: Math.min(errTxt.contentHeight + 4, Math.max(64, centerArea.height - 96))
                        contentWidth: width
                        contentHeight: errTxt.contentHeight
                        clip: true
                        boundsBehavior: Flickable.StopAtBounds

                        TextEdit {
                            id: errTxt
                            width: errFlick.width
                            readOnly: true
                            selectByMouse: true
                            persistentSelection: true
                            wrapMode: TextEdit.Wrap
                            color: omarchyTheme.brightForeground
                            selectionColor: omarchyTheme.accent
                            selectedTextColor: omarchyTheme.background
                            font.family: "monospace"
                            font.pixelSize: 13
                            text: enrollBridge.errorText
                        }
                    }
                }
            }
        }

        // Clean Linux / Material-Omarchy bottom action bar (left Cancel, right Primary)
        RowLayout {
            Layout.fillWidth: true
            spacing: 12

            Button {
                id: cancelBtn
                visible: win.stage !== "complete"
                Layout.preferredHeight: 40
                leftPadding: 14
                rightPadding: 14
                text: "Cancel"
                onClicked: {
                    enrollBridge.cancel()
                    Qt.quit()
                }

                contentItem: Text {
                    text: cancelBtn.text
                    color: cancelBtn.hovered ? omarchyTheme.brightForeground : omarchyTheme.foreground
                    font.pixelSize: 14
                    font.weight: Font.Medium
                    horizontalAlignment: Text.AlignHCenter
                    verticalAlignment: Text.AlignVCenter
                }

                background: Rectangle {
                    radius: 8
                    color: cancelBtn.hovered ? omarchyTheme.surface : "transparent"
                    border.color: cancelBtn.hovered ? omarchyTheme.border : "transparent"
                    border.width: 1
                }
            }

            Item { Layout.fillWidth: true }

            Button {
                id: primaryBtn
                visible: win.stage === "welcome" || win.stage === "complete" || win.stage === "error"
                Layout.preferredHeight: 40
                leftPadding: 22
                rightPadding: 22
                text: {
                    switch (win.stage) {
                    case "welcome": return "Start enrollment"
                    case "complete": return "Done"
                    case "error": return "Try again"
                    default: return ""
                    }
                }
                onClicked: {
                    if (win.stage === "welcome" || win.stage === "error") {
                        enrollBridge.start()
                    } else if (win.stage === "complete") {
                        Qt.quit()
                    }
                }

                contentItem: Text {
                    text: primaryBtn.text
                    color: omarchyTheme.background
                    font.pixelSize: 14
                    font.weight: Font.DemiBold
                    horizontalAlignment: Text.AlignHCenter
                    verticalAlignment: Text.AlignVCenter
                }

                background: Rectangle {
                    radius: 8
                    color: primaryBtn.down
                           ? Qt.darker(omarchyTheme.accent, 1.15)
                           : (primaryBtn.hovered ? omarchyTheme.accentBright : omarchyTheme.accent)
                    Behavior on color { ColorAnimation { duration: 110 } }
                }
            }
        }
    }
}
