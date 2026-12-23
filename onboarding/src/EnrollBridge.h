#pragma once

#include <QImage>
#include <QObject>
#include <QProcess>
#include <QString>

class EnrollBridge : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString stage READ stage NOTIFY stateChanged)
    Q_PROPERTY(QString hint READ hint NOTIFY stateChanged)
    Q_PROPERTY(QString errorText READ errorText NOTIFY stateChanged)
    Q_PROPERTY(QString userName READ userName CONSTANT)
    Q_PROPERTY(int pass READ pass NOTIFY stateChanged)
    Q_PROPERTY(int totalPasses READ totalPasses NOTIFY stateChanged)
    Q_PROPERTY(bool faceDetected READ faceDetected NOTIFY stateChanged)
    Q_PROPERTY(double angleDeg READ angleDeg NOTIFY stateChanged)
    Q_PROPERTY(double radius READ radius NOTIFY stateChanged)
    Q_PROPERTY(int sectorsMask READ sectorsMask NOTIFY stateChanged)
    Q_PROPERTY(int sectorsCount READ sectorsCount NOTIFY stateChanged)
    Q_PROPERTY(int sectorsFilled READ sectorsFilled NOTIFY stateChanged)
    Q_PROPERTY(int capturesKept READ capturesKept NOTIFY stateChanged)
    Q_PROPERTY(QImage currentFrame READ currentFrame NOTIFY frameUpdated)

public:
    explicit EnrollBridge(QString userName, QString cliBinary, QObject *parent = nullptr);
    ~EnrollBridge() override;

    QString stage() const { return m_stage; }
    QString hint() const { return m_hint; }
    QString errorText() const { return m_errorText; }
    QString userName() const { return m_userName; }
    int pass() const { return m_pass; }
    int totalPasses() const { return m_totalPasses; }
    bool faceDetected() const { return m_faceDetected; }
    double angleDeg() const { return m_angleDeg; }
    double radius() const { return m_radius; }
    int sectorsMask() const { return m_sectorsMask; }
    int sectorsCount() const { return m_sectorsCount; }
    int sectorsFilled() const { return m_sectorsFilled; }
    int capturesKept() const { return m_capturesKept; }
    QImage currentFrame() const { return m_currentFrame; }

    Q_INVOKABLE void start();
    Q_INVOKABLE void continueSecondScan();
    Q_INVOKABLE void finishWithOneScan();
    Q_INVOKABLE void cancel();
    Q_INVOKABLE void copyToClipboard(const QString &text) const;

signals:
    void stateChanged();
    void frameUpdated();

private slots:
    void onReadyReadStdout();
    void onReadyReadStderr();
    void onProcessFinished(int exitCode, QProcess::ExitStatus exitStatus);
    void onProcessError(QProcess::ProcessError err);

private:
    void handleJsonLine(const QByteArray &line);
    void sendCommand(const char *cmd);
    void stopProcess();

    QString m_userName;
    QString m_cliBinary;
    QProcess *m_proc = nullptr;
    QByteArray m_stdoutBuf;
    QString m_stderrAccum;

    QString m_stage = QStringLiteral("welcome");
    QString m_hint = QStringLiteral("Position your face within the frame");
    QString m_errorText;
    int m_pass = 1;
    int m_totalPasses = 2;
    bool m_faceDetected = false;
    double m_angleDeg = 0.0;
    double m_radius = 0.0;
    int m_sectorsMask = 0;
    int m_sectorsCount = 12;
    int m_sectorsFilled = 0;
    int m_capturesKept = 0;
    QImage m_currentFrame;
};
