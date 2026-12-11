#pragma once

#include <QColor>
#include <QDir>
#include <QFile>
#include <QObject>
#include <QRegularExpression>
#include <QString>
#include <QTextStream>

/// Reads live Omarchy theme colors from ~/.local/state/omarchy/current/theme/colors.toml
/// (falling back to a crisp dark Linux palette when run outside Omarchy).
class OmarchyTheme : public QObject {
    Q_OBJECT
    Q_PROPERTY(QColor background READ background CONSTANT)
    Q_PROPERTY(QColor surface READ surface CONSTANT)
    Q_PROPERTY(QColor border READ border CONSTANT)
    Q_PROPERTY(QColor foreground READ foreground CONSTANT)
    Q_PROPERTY(QColor brightForeground READ brightForeground CONSTANT)
    Q_PROPERTY(QColor muted READ muted CONSTANT)
    Q_PROPERTY(QColor accent READ accent CONSTANT)
    Q_PROPERTY(QColor accentBright READ accentBright CONSTANT)
    Q_PROPERTY(QColor danger READ danger CONSTANT)
    Q_PROPERTY(QColor success READ success CONSTANT)
    Q_PROPERTY(QString themeName READ themeName CONSTANT)

public:
    explicit OmarchyTheme(QObject *parent = nullptr) : QObject(parent) {
        load();
    }

    QColor background() const { return m_background; }
    QColor surface() const { return m_surface; }
    QColor border() const { return m_border; }
    QColor foreground() const { return m_foreground; }
    QColor brightForeground() const { return m_brightForeground; }
    QColor muted() const { return m_muted; }
    QColor accent() const { return m_accent; }
    QColor accentBright() const { return m_accentBright; }
    QColor danger() const { return m_danger; }
    QColor success() const { return m_success; }
    QString themeName() const { return m_themeName; }

private:
    void load() {
        const QString home = QDir::homePath();
        const QString stateDir = home + QStringLiteral("/.local/state/omarchy/current");

        QFile nameFile(stateDir + QStringLiteral("/theme.name"));
        if (nameFile.open(QIODevice::ReadOnly | QIODevice::Text)) {
            m_themeName = QString::fromUtf8(nameFile.readAll()).trimmed();
        }

        const QStringList candidates = {
            stateDir + QStringLiteral("/theme/colors.toml"),
            home + QStringLiteral("/.config/omarchy/current/theme/colors.toml"),
        };

        QFile f;
        for (const QString &path : candidates) {
            if (QFile::exists(path)) {
                f.setFileName(path);
                if (f.open(QIODevice::ReadOnly | QIODevice::Text)) {
                    break;
                }
            }
        }
        if (!f.isOpen()) return;

        static const QRegularExpression re(
            QStringLiteral("^\\s*([a-zA-Z0-9_]+)\\s*=\\s*\"(#[0-9a-fA-F]{6,8})\"")
        );

        QHash<QString, QColor> map;
        QTextStream in(&f);
        while (!in.atEnd()) {
            const QString line = in.readLine();
            const QRegularExpressionMatch m = re.match(line);
            if (m.hasMatch()) {
                QColor c(m.captured(2));
                if (c.isValid()) {
                    map.insert(m.captured(1), c);
                }
            }
        }

        auto pick = [&](const QStringList &keys, QColor fallback) -> QColor {
            for (const QString &k : keys) {
                if (map.contains(k)) return map.value(k);
            }
            return fallback;
        };

        m_background = pick({QStringLiteral("background"), QStringLiteral("dark_background")}, m_background);
        m_surface = pick({QStringLiteral("lighter_background"), QStringLiteral("selection")}, m_background.lighter(135));
        m_border = pick({QStringLiteral("border"), QStringLiteral("dark_foreground")}, m_surface.lighter(130));
        m_foreground = pick({QStringLiteral("light_foreground"), QStringLiteral("foreground")}, m_foreground);
        m_brightForeground = pick({QStringLiteral("bright_foreground"), QStringLiteral("color15"), QStringLiteral("foreground")}, m_brightForeground);
        m_muted = pick({QStringLiteral("muted"), QStringLiteral("comment")}, m_muted);
        m_accent = pick({QStringLiteral("accent"), QStringLiteral("cyan"), QStringLiteral("blue")}, m_accent);
        m_accentBright = pick({QStringLiteral("bright_cyan"), QStringLiteral("bright_blue"), QStringLiteral("accent")}, m_accent.lighter(120));
        m_danger = pick({QStringLiteral("red"), QStringLiteral("bright_red")}, m_danger);
        m_success = pick({QStringLiteral("accent"), QStringLiteral("green")}, m_accent);
    }

    QColor m_background{QStringLiteral("#111317")};
    QColor m_surface{QStringLiteral("#1A1E24")};
    QColor m_border{QStringLiteral("#2A313C")};
    QColor m_foreground{QStringLiteral("#B4BDC7")};
    QColor m_brightForeground{QStringLiteral("#F2F5F8")};
    QColor m_muted{QStringLiteral("#768291")};
    QColor m_accent{QStringLiteral("#4C8DFF")};
    QColor m_accentBright{QStringLiteral("#78A9FF")};
    QColor m_danger{QStringLiteral("#E5484D")};
    QColor m_success{QStringLiteral("#29A298")};
    QString m_themeName;
};
