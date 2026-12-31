// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

#pragma once

#include <QWidget>
#include <memory>

namespace Vapor {

/// In CMake, use add_subdirectory(vapor/sdk/qt) and
/// target_link_libraries(myapp PRIVATE Vapor::Panel).
/// Add the panel to a layout, then call setContext when the selection changes.
/// Pass an absolute path to a trusted Vapor executable to bundle it with the app.
/// The panel can also find an installed copy. Setup uses Rex. Requests use pipes.
class AgentPanel final : public QWidget {
    Q_OBJECT
public:
    explicit AgentPanel(QWidget *parent = nullptr, const QString &executable = {});
    ~AgentPanel() override;

    /// Only this text and the person's question leave the app, after review.
    /// Changing the selection revokes the review and stops any pending answer.
    void setContext(const QString &text);

signals:
    /// Plain, untrusted text. Never interpret a reply as a command or markup.
    void replyReady(const QString &text);

private:
    bool eventFilter(QObject *source, QEvent *event) override;
    struct State;
    std::unique_ptr<State> d;
};

} // namespace Vapor
