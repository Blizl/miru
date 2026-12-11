#include <QCommandLineOption>
#include <QCommandLineParser>
#include <QGuiApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QStandardPaths>
#include <QUrl>

#include "CircularVideoItem.h"
#include "EnrollBridge.h"
#include "Theme.h"

int main(int argc, char *argv[]) {
    QGuiApplication app(argc, argv);
    QGuiApplication::setApplicationName(QStringLiteral("miru-enroll"));
    QGuiApplication::setDesktopFileName(QStringLiteral("miru-enroll"));
    QQuickStyle::setStyle(QStringLiteral("Basic"));

    QCommandLineParser parser;
    parser.setApplicationDescription(QStringLiteral("Guided face enrollment for Miru"));
    parser.addHelpOption();

    QString defaultUser = qEnvironmentVariable("USER");
    if (defaultUser.isEmpty()) {
        defaultUser = qEnvironmentVariable("LOGNAME", QStringLiteral("user"));
    }
    QCommandLineOption userOpt(QStringLiteral("user"), QStringLiteral("User to enroll"), QStringLiteral("user"), defaultUser);
    QCommandLineOption cliOpt(QStringLiteral("cli"), QStringLiteral("Path to miru CLI binary"), QStringLiteral("path"), QString());
    parser.addOption(userOpt);
    parser.addOption(cliOpt);
    parser.process(app);

    QString cliBin = parser.value(cliOpt);
    if (cliBin.isEmpty()) {
        cliBin = QStandardPaths::findExecutable(QStringLiteral("miru"));
        if (cliBin.isEmpty()) {
            cliBin = QStringLiteral("/usr/bin/miru");
        }
    }

    qmlRegisterType<CircularVideoItem>("MiruEnroll", 1, 0, "CircularVideoItem");

    EnrollBridge bridge(parser.value(userOpt), cliBin);
    OmarchyTheme theme;

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("enrollBridge"), &bridge);
    engine.rootContext()->setContextProperty(QStringLiteral("omarchyTheme"), &theme);

    const QUrl url(QStringLiteral("qrc:/qt/qml/MiruEnroll/qml/Main.qml"));
    QObject::connect(
        &engine,
        &QQmlApplicationEngine::objectCreationFailed,
        &app,
        []() { QCoreApplication::exit(-1); },
        Qt::QueuedConnection
    );
    engine.load(url);

    return app.exec();
}
