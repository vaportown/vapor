// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#include "Bridge.h"
#include <QDir>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QPointer>
#include <QStandardPaths>
#include <QtEndian>

namespace Vapor {
namespace {
constexpr int limit = 800 * 1024;

// Match the app client on a GUI launch, including Homebrew and user installs.
// A relative PATH entry could otherwise resolve to a program in the project.
QStringList directories()
{
    const auto home = QDir::home();
    return {home.filePath(".local/bin"), "/opt/homebrew/bin", "/usr/local/bin",
            home.filePath(".bun/bin"), home.filePath(".cargo/bin"),
            "/usr/bin", "/bin", "/usr/sbin", "/sbin"};
}

QString executable(const QString &path)
{
    if (!path.isEmpty()) {
        const QFileInfo file(path);
        return file.isAbsolute() && file.isFile() && file.isExecutable() ? path : QString();
    }
    return QStandardPaths::findExecutable("vapor", directories());
}

bool personal()
{
    for (auto key : {"VAPOR_SESSION_ID", "VAPOR_SESSION_TOKEN", "VAPOR_SESSION_CREDENTIAL",
                     "VAPOR_SESSION_LINK_CREDENTIAL", "VAPOR_TASK_ID", "VAPOR_ACCOUNT_ID",
                     "VAPOR_AUTH_TOKEN", "VAPOR_CLOUD_TOKEN", "VAPOR_HOST_ID",
                     "VAPOR_DAEMON_URL", "VAPOR_OPENCODE_CHILD"}) {
        if (qEnvironmentVariableIsSet(key))
            return false;
    }
    return true;
}

QProcessEnvironment desktop()
{
    QProcessEnvironment env;
    env.insert("PATH", directories().join(QDir::listSeparator()));
    for (auto key : {"HOME", "LANG", "LC_ALL", "TMPDIR", "XDG_RUNTIME_DIR",
                     "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "DISPLAY",
                     "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "DO_NOT_TRACK"}) {
        if (qEnvironmentVariableIsSet(key))
            env.insert(key, qEnvironmentVariable(key));
    }
    return env;
}

QByteArray request(const QString &context, const QString &question)
{
    QJsonObject prompt{{"system", context}, {"user", question}, {"maxTokens", 2048},
                       {"temperature", 0.2}};
    auto json = QJsonDocument(QJsonObject{{"version", 1}, {"prompt", prompt}})
                    .toJson(QJsonDocument::Compact);
    QByteArray packet(4, '\0');
    qToBigEndian<quint32>(json.size(), packet.data());
    return packet + json;
}
} // namespace

Bridge::Bridge(const QString &executable, QObject *parent) : QObject(parent), path(executable)
{
    timer.setSingleShot(true);
    connect(&timer, &QTimer::timeout, this, [this] { finish("timeout"); });
}

Bridge::~Bridge() { cancel(); }

void Bridge::start(Action next, const QString &name, const QString &context,
                   const QString &question)
{
    cancel();
    if (!personal())
        return finish("session");
    const auto program = executable(path);
    if (program.isEmpty())
        return finish("missing");

    action = next;
    provider = name;
    if (action == Ask)
        outgoing = request(context, question);
    child = new QProcess;
    child->setWorkingDirectory(QDir::homePath());
    child->setProcessEnvironment(desktop());
    child->setStandardErrorFile(QProcess::nullDevice());
    if (action == Setup)
        child->setStandardOutputFile(QProcess::nullDevice());
    connect(child, &QProcess::readyReadStandardOutput, this, &Bridge::read);
    connect(child, &QProcess::errorOccurred, this, [this](QProcess::ProcessError error) {
        if (error == QProcess::FailedToStart)
            finish("missing");
    });
    connect(child, &QProcess::finished, this, [this](int code, QProcess::ExitStatus status) {
        if (action == Setup)
            return finish(code == 0 && status == QProcess::NormalExit ? "" : "setup");
        QPointer<Bridge> alive(this);
        read();
        if (alive && child == sender())
            finish("invalidResponse");
    });
    timer.start(action == Setup ? 65000 : 8000);
    child->start(program, action == Setup ? QStringList{"agent", "setup"}
                                          : QStringList{"agent", name, "--stdio"});
}

void Bridge::read()
{
    incoming += child->read(limit + 5 - incoming.size());
    if (incoming.size() < 4)
        return;
    const auto size = qFromBigEndian<quint32>(incoming.constData());
    if (!size || size > limit || incoming.size() > size + 4 || child->bytesAvailable())
        return finish("invalidResponse");
    if (incoming.size() < size + 4)
        return;

    const auto frame = QJsonDocument::fromJson(incoming.mid(4)).object();
    incoming.clear();
    const auto issue = frame.value("issue");
    if (!greeted) {
        if (frame.value("version") != QJsonValue(1) || frame.value("provider") != provider ||
            !frame.value("ready").isBool())
            return finish("invalidResponse");
        if (!frame.value("ready").toBool()) {
            const auto why = issue.toString();
            return finish(why.isEmpty() ? "vaporUnavailable" : why);
        }
        if (!issue.isNull() && !issue.isUndefined())
            return finish("invalidResponse");
        if (action == Check)
            return finish();
        greeted = true;
        timer.start(112000);
        if (child->write(outgoing) != outgoing.size())
            return finish("generationFailed");
        outgoing.clear();
        return;
    }
    if (issue.isString() && !issue.toString().isEmpty())
        return finish(issue.toString());
    const auto reply = frame.value("text").toString();
    if (frame.size() != 1 || reply.trimmed().isEmpty() || reply.toUtf8().size() > 128 * 1024)
        return finish("invalidResponse");
    finish({}, reply);
}

void Bridge::finish(const QString &issue, const QString &reply)
{
    cancel();
    emit done(issue, reply);
}

void Bridge::cancel()
{
    timer.stop();
    incoming.clear();
    outgoing.clear();
    greeted = false;
    if (!child)
        return;
    // EOF cancels the turn. Give Vapor time to reap the client and release
    // the login, even if the host removes the panel during a request.
    child->disconnect(this);
    if (child->state() == QProcess::NotRunning) {
        child->deleteLater();
    } else {
        connect(child, &QProcess::finished, child, &QObject::deleteLater);
        connect(child, &QProcess::errorOccurred, child, [process = child](QProcess::ProcessError error) {
            if (error == QProcess::FailedToStart)
                process->deleteLater();
        });
        child->closeWriteChannel();
        // Setup installs a service and opens Rex. Stopping the wait in the
        // app must leave that work alone, even if it takes several seconds.
        if (action != Setup)
            QTimer::singleShot(8000, child, &QProcess::kill);
    }
    child = nullptr;
}
} // namespace Vapor
