#include "EnrollBridge.h"

#include <QByteArray>
#include <QClipboard>
#include <QGuiApplication>
#include <QJsonDocument>
#include <QJsonObject>
#include <QStandardPaths>
#include <unistd.h>

EnrollBridge::EnrollBridge(QString userName, QString cliBinary, QObject *parent)
    : QObject(parent),
      m_userName(std::move(userName)),
      m_cliBinary(std::move(cliBinary)) {}

EnrollBridge::~EnrollBridge() {
    stopProcess();
}

void EnrollBridge::start() {
    stopProcess();

    m_errorText.clear();
    m_stderrAccum.clear();
    m_stdoutBuf.clear();
    m_sectorsMask = 0;
    m_sectorsFilled = 0;
    m_pass = 1;
    m_faceDetected = false;
    m_radius = 0.0;
    m_capturesKept = 0;
    m_stage = QStringLiteral("connecting");
    m_hint = QStringLiteral("Starting camera…");
    emit stateChanged();

    m_proc = new QProcess(this);
    connect(m_proc, &QProcess::readyReadStandardOutput, this, &EnrollBridge::onReadyReadStdout);
    connect(m_proc, &QProcess::readyReadStandardError, this, &EnrollBridge::onReadyReadStderr);
    connect(m_proc, qOverload<int, QProcess::ExitStatus>(&QProcess::finished),
            this, &EnrollBridge::onProcessFinished);
    connect(m_proc, &QProcess::errorOccurred, this, &EnrollBridge::onProcessError);

    const QStringList cliArgs = {
        QStringLiteral("enroll-stream"),
        QStringLiteral("--user"),
        m_userName,
        QStringLiteral("--passes"),
        QStringLiteral("1"),
    };

    if (::geteuid() == 0) {
        m_proc->start(m_cliBinary, cliArgs);
        return;
    }

    // Announce the pkexec prompt to Omarchy's polkit overlay if available.
    const QString omarchyShell = QStandardPaths::findExecutable(QStringLiteral("omarchy-shell"));
    if (!omarchyShell.isEmpty()) {
        QStringList fullCmd;
        fullCmd << m_cliBinary << cliArgs;
        QProcess::execute(omarchyShell, {
            QStringLiteral("-q"),
            QStringLiteral("omarchy.polkit"),
            QStringLiteral("expect"),
            fullCmd.join(QLatin1Char(' ')),
            QStringLiteral("Enroll your face in Miru"),
        });
    }

    QStringList pkexecArgs;
    pkexecArgs << m_cliBinary << cliArgs;
    m_proc->start(QStringLiteral("pkexec"), pkexecArgs);
}

void EnrollBridge::continueSecondScan() {
    sendCommand("continue");
}

void EnrollBridge::finishWithOneScan() {
    sendCommand("finish");
}

void EnrollBridge::cancel() {
    sendCommand("cancel");
    stopProcess();
}

void EnrollBridge::copyToClipboard(const QString &text) const {
    if (auto *clipboard = QGuiApplication::clipboard()) {
        clipboard->setText(text, QClipboard::Clipboard);
        if (clipboard->supportsSelection()) {
            clipboard->setText(text, QClipboard::Selection);
        }
    }
}

void EnrollBridge::sendCommand(const char *cmd) {
    if (m_proc && m_proc->state() == QProcess::Running) {
        const QByteArray payload = QByteArrayLiteral("{\"cmd\":\"") + cmd + QByteArrayLiteral("\"}\n");
        m_proc->write(payload);
        m_proc->waitForBytesWritten(200);
    }
}

void EnrollBridge::stopProcess() {
    if (!m_proc) return;
    m_proc->disconnect(this);
    if (m_proc->state() != QProcess::NotRunning) {
        m_proc->closeWriteChannel();
        if (!m_proc->waitForFinished(400)) {
            m_proc->terminate();
            if (!m_proc->waitForFinished(400)) {
                m_proc->kill();
            }
        }
    }
    m_proc->deleteLater();
    m_proc = nullptr;
}

void EnrollBridge::onReadyReadStdout() {
    if (!m_proc) return;
    m_stdoutBuf.append(m_proc->readAllStandardOutput());
    while (true) {
        const int nl = m_stdoutBuf.indexOf('\n');
        if (nl < 0) break;
        const QByteArray line = m_stdoutBuf.left(nl).trimmed();
        m_stdoutBuf.remove(0, nl + 1);
        if (!line.isEmpty()) {
            handleJsonLine(line);
        }
    }
}

void EnrollBridge::onReadyReadStderr() {
    if (!m_proc) return;
    m_stderrAccum.append(QString::fromUtf8(m_proc->readAllStandardError()));
}

void EnrollBridge::handleJsonLine(const QByteArray &line) {
    QJsonParseError err{};
    const QJsonDocument doc = QJsonDocument::fromJson(line, &err);
    if (err.error != QJsonParseError::NoError || !doc.isObject()) {
        return;
    }

    const QJsonObject obj = doc.object();
    const QString type = obj.value(QStringLiteral("type")).toString();

    if (type == QStringLiteral("error")) {
        const QString rawErr = obj.value(QStringLiteral("error")).toString();
        m_stage = QStringLiteral("error");
        m_errorText = rawErr.isEmpty() ? QStringLiteral("Enrollment failed") : rawErr;
        m_hint = m_errorText;
        emit stateChanged();
        return;
    }

    if (type == QStringLiteral("complete")) {
        m_stage = QStringLiteral("complete");
        m_sectorsMask = (1 << m_sectorsCount) - 1;
        m_sectorsFilled = m_sectorsCount;
        m_capturesKept = obj.value(QStringLiteral("captures")).toInt();
        m_hint = obj.value(QStringLiteral("hint")).toString(QStringLiteral("Face ID is now set up."));
        emit stateChanged();
        return;
    }

    if (type == QStringLiteral("frame")) {
        const QString jpegB64 = obj.value(QStringLiteral("jpeg_b64")).toString();
        if (!jpegB64.isEmpty()) {
            const QByteArray raw = QByteArray::fromBase64(jpegB64.toLatin1());
            QImage img;
            if (img.loadFromData(raw, "JPEG")) {
                m_currentFrame = std::move(img);
                emit frameUpdated();
            }
        }

        m_stage = obj.value(QStringLiteral("stage")).toString(m_stage);
        m_pass = obj.value(QStringLiteral("pass")).toInt(m_pass);
        m_totalPasses = obj.value(QStringLiteral("total_passes")).toInt(m_totalPasses);
        m_hint = obj.value(QStringLiteral("hint")).toString(m_hint);
        m_faceDetected = obj.value(QStringLiteral("face_detected")).toBool(false);
        m_angleDeg = obj.value(QStringLiteral("angle_deg")).toDouble(0.0);
        m_radius = obj.value(QStringLiteral("radius")).toDouble(0.0);
        m_sectorsMask = obj.value(QStringLiteral("sectors_mask")).toInt(0);
        m_sectorsCount = obj.value(QStringLiteral("sectors_count")).toInt(12);
        m_sectorsFilled = obj.value(QStringLiteral("sectors_filled")).toInt(0);
        emit stateChanged();
    }
}

void EnrollBridge::onProcessFinished(int exitCode, QProcess::ExitStatus exitStatus) {
    if (m_stage == QStringLiteral("complete") || m_stage == QStringLiteral("error")) {
        return;
    }
    if (exitStatus == QProcess::NormalExit && exitCode == 126) {
        // User dismissed the polkit authentication dialog.
        m_stage = QStringLiteral("welcome");
        m_errorText.clear();
        emit stateChanged();
        return;
    }
    m_stage = QStringLiteral("error");
    const QString detail = m_stderrAccum.trimmed();
    m_errorText = detail.isEmpty()
        ? QStringLiteral("Enrollment ended unexpectedly (code %1).").arg(exitCode)
        : detail;
    m_hint = m_errorText;
    emit stateChanged();
}

void EnrollBridge::onProcessError(QProcess::ProcessError) {
    if (m_stage == QStringLiteral("complete")) return;
    m_stage = QStringLiteral("error");
    m_errorText = QStringLiteral("Could not launch %1.").arg(m_cliBinary);
    m_hint = m_errorText;
    emit stateChanged();
}
