// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#pragma once

#include <QProcess>
#include <QTimer>

namespace Vapor {

// One child per check, setup, or approved request. Never forward a child's
// diagnostics to the UI. A failed check cannot run setup or trigger a retry.
class Bridge final : public QObject {
    Q_OBJECT
public:
    explicit Bridge(const QString &executable, QObject *parent);
    ~Bridge() override;
    enum Action { Check, Setup, Ask };
    void start(Action action, const QString &provider, const QString &context = {},
               const QString &question = {});
    void cancel();

signals:
    void done(const QString &issue, const QString &reply);

private:
    void read();
    void finish(const QString &issue = {}, const QString &reply = {});
    QString path, provider;
    Action action = Check;
    QProcess *child = nullptr;
    QTimer timer;
    QByteArray incoming, outgoing;
    bool greeted = false;
};

} // namespace Vapor
