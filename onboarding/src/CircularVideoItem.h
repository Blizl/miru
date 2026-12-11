#pragma once

#include <QColor>
#include <QImage>
#include <QPainter>
#include <QPainterPath>
#include <QQuickPaintedItem>

/// Renders the live mirrored camera frame clipped cleanly to a circular disc
/// with smooth bilinear filtering and an optional dark completion veil.
class CircularVideoItem : public QQuickPaintedItem {
    Q_OBJECT
    Q_PROPERTY(QImage frame READ frame WRITE setFrame NOTIFY frameChanged)
    Q_PROPERTY(qreal veilOpacity READ veilOpacity WRITE setVeilOpacity NOTIFY veilOpacityChanged)

public:
    explicit CircularVideoItem(QQuickItem *parent = nullptr)
        : QQuickPaintedItem(parent) {
        setAntialiasing(true);
        setMipmap(true);
    }

    QImage frame() const { return m_frame; }

    void setFrame(const QImage &img) {
        m_frame = img;
        update();
        emit frameChanged();
    }

    qreal veilOpacity() const { return m_veilOpacity; }

    void setVeilOpacity(qreal v) {
        if (qFuzzyCompare(m_veilOpacity, v)) return;
        m_veilOpacity = v;
        update();
        emit veilOpacityChanged();
    }

    void paint(QPainter *painter) override {
        painter->setRenderHint(QPainter::Antialiasing, true);
        painter->setRenderHint(QPainter::SmoothPixmapTransform, true);

        const QRectF bounds(0, 0, width(), height());
        QPainterPath clip;
        clip.addEllipse(bounds);
        painter->setClipPath(clip);

        // Subtle dark circular backdrop before first frame arrives.
        painter->fillRect(bounds, QColor(0x16, 0x16, 0x1A));

        if (!m_frame.isNull()) {
            painter->drawImage(bounds, m_frame);
        }

        if (m_veilOpacity > 0.001) {
            QColor veil(10, 12, 14);
            veil.setAlphaF(qBound(0.0, m_veilOpacity, 1.0));
            painter->fillRect(bounds, veil);
        }
    }

signals:
    void frameChanged();
    void veilOpacityChanged();

private:
    QImage m_frame;
    qreal m_veilOpacity = 0.0;
};
