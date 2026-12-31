// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

#include "AgentPanel.h"
#include "Bridge.h"
#include <QApplication>
#include <QClipboard>
#include <QComboBox>
#include <QKeyEvent>
#include <QLabel>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QScrollBar>
#include <QShortcut>
#include <QVBoxLayout>

namespace Vapor {

struct AgentPanel::State {
    enum Phase { Checking, Unavailable, SettingUp, Draft, Review, Sending, Answer };
    Phase phase = Checking;
    AgentPanel *panel;
    Bridge bridge;
    QString context, question, reply;
    QComboBox *provider = new QComboBox;
    QLabel *status = new QLabel;
    QLabel *title = new QLabel;
    QPlainTextEdit *editor = new QPlainTextEdit;
    QPlainTextEdit *preview = new QPlainTextEdit;
    QPushButton *check = new QPushButton(tr("Check"));
    QPushButton *setup = new QPushButton(tr("Set up in Rex"));
    QPushButton *review = new QPushButton(tr("Review"));
    QPushButton *back = new QPushButton;
    QPushButton *primary = new QPushButton;

    State(AgentPanel *owner, const QString &path) : panel(owner), bridge(path, owner)
    {
        auto layout = new QVBoxLayout(panel);
        auto top = new QHBoxLayout;
        auto bottom = new QHBoxLayout;
        auto label = new QLabel(tr("Coding subscription"));
        label->setBuddy(provider);
        provider->setAccessibleName(label->text());
        provider->addItem("Codex", "codex");
        provider->addItem("Claude Code", "claude");
        provider->addItem("Antigravity", "agy");
        check->setToolTip(tr("Check the selected login without sending text"));
        top->addWidget(provider, 1);
        top->addWidget(check);
        for (auto field : {title, status}) {
            field->setTextFormat(Qt::PlainText);
            field->setWordWrap(true);
        }
        auto font = title->font();
        font.setBold(true);
        title->setFont(font);
        editor->setAccessibleName(tr("Question"));
        editor->setPlaceholderText(tr("What would you like to know?"));
        preview->setReadOnly(true);
        preview->setTabChangesFocus(true);
        preview->installEventFilter(panel);
        back->installEventFilter(panel);
        primary->installEventFilter(panel);
        editor->setTabChangesFocus(true);
        for (auto button : {check, setup, review, back, primary})
            button->setAutoDefault(false);
        // A second click at Review must never send the request.
        bottom->addWidget(review);
        bottom->addWidget(back);
        bottom->addStretch();
        bottom->addWidget(primary);
        layout->addWidget(label);
        layout->addLayout(top);
        layout->addWidget(status);
        layout->addWidget(setup, 0, Qt::AlignLeft);
        layout->addSpacing(4);
        layout->addWidget(title);
        layout->addWidget(editor, 1);
        layout->addWidget(preview, 1);
        layout->addLayout(bottom);

        connect(provider, &QComboBox::currentIndexChanged, panel, [this] { probe(); });
        connect(check, &QPushButton::clicked, panel, [this] { probe(); });
        connect(setup, &QPushButton::clicked, panel, [this] {
            show(SettingUp, tr("Setting up Vapor. Rex will open even if you stop waiting."));
            bridge.start(Bridge::Setup, {});
        });
        connect(back, &QPushButton::clicked, panel, [this] { edit(); });
        connect(review, &QPushButton::clicked, panel, [this] { advance(); });
        connect(primary, &QPushButton::clicked, panel, [this] { advance(); });
        connect(editor, &QPlainTextEdit::textChanged, panel, [this] {
            if (phase == Draft)
                draft();
        });
        connect(&bridge, &Bridge::done, panel, [this](const QString &issue, const QString &text) {
            if (!issue.isEmpty())
                return failed(issue);
            if (phase == Checking)
                return draft();
            if (phase == SettingUp)
                return show(Unavailable, tr("Add a login in Vapor, then choose Check."));
            if (phase != Sending || text.isEmpty())
                return failed("invalidResponse");
            reply = text;
            preview->setPlainText(text);
            show(Answer, tr("Reply from %1").arg(provider->currentText()));
            preview->setFocus();
            emit panel->replyReady(text);
        });
        auto escape = new QShortcut(QKeySequence(Qt::Key_Escape), panel);
        escape->setContext(Qt::WidgetWithChildrenShortcut);
        connect(escape, &QShortcut::activated, panel, [this] {
            if (phase == Sending || phase == Review || phase == SettingUp)
                edit();
        });
        probe();
    }

    void probe()
    {
        show(Checking, tr("Checking the login…"));
        bridge.start(Bridge::Check, provider->currentData().toString());
    }

    void show(Phase next, const QString &message)
    {
        phase = next;
        status->setText(message);
        const bool busy = phase == Checking || phase == Sending || phase == SettingUp;
        const bool reviewing = phase == Review || phase == Sending;
        const bool reading = reviewing || phase == Answer;
        provider->setEnabled(!busy && !reviewing);
        check->setEnabled(!busy && !reading);
        setup->setVisible(phase == Unavailable);
        title->setText(reviewing ? tr("Text to send") : phase == Answer ? tr("Reply") : tr("Your question"));
        preview->setAccessibleName(title->text());
        preview->setVisible(reading);
        if (!reading) {
            preview->clear();
            question.clear();
            reply.clear();
        }
        editor->setVisible(!reading);
        back->setVisible(reading || phase == SettingUp);
        back->setText(phase == SettingUp ? tr("Stop waiting") : phase == Sending ? tr("Cancel")
                         : phase == Answer ? tr("Edit question") : tr("Back"));
        review->setVisible(!busy && !reading);
        review->setEnabled(phase == Draft);
        primary->setVisible(phase == Review || phase == Answer);
        primary->setText(phase == Review ? tr("Send") : tr("Copy reply"));
    }

    void draft()
    {
        const QString words = editor->toPlainText();
        const bool fits = words.toUtf8().size() + context.toUtf8().size() <= 129 * 1024;
        show(Draft, !fits ? tr("Shorten the question or selection to fit 129 KB.")
            : context.isEmpty() ? tr("Review your question before sending it online.")
                                : tr("Review the selected text and your question before sending them online."));
        review->setEnabled(fits && !words.trimmed().isEmpty());
    }

    void edit(bool focus = true)
    {
        bridge.cancel();
        if (phase == SettingUp) {
            show(Unavailable, tr("Setup can continue in Rex. Choose Check when you’ve signed in."));
            setup->hide();
            return;
        }
        draft();
        if (focus)
            editor->setFocus();
    }

    void advance()
    {
        if (phase == Draft) {
            question = editor->toPlainText();
            preview->setPlainText(context.isEmpty() ? question : context + "\n\n" + question);
            show(Review, tr("Send this text to %1? Your login’s usage limits and charges apply.").arg(provider->currentText()));
            preview->setFocus();
        } else if (phase == Review) {
            show(Sending, tr("Waiting for %1…").arg(provider->currentText()));
            bridge.start(Bridge::Ask, provider->currentData().toString(), context, question);
        } else if (phase == Answer) {
            QApplication::clipboard()->setText(reply);
            primary->setText(tr("Copied"));
        }
    }

    void failed(const QString &issue)
    {
        if (issue == "missing" || issue == "session") {
            show(Unavailable, issue == "missing"
                 ? tr("Install Vapor and Rex, then choose Check.")
                 : tr("Open this app outside an agent session with the default local Vapor service."));
            setup->hide();
        } else if (issue == "vaporUnavailable" || issue == "setup") {
            show(Unavailable, issue == "setup" ? tr("Setup couldn’t finish. Check that Vapor and Rex are installed.")
                                              : tr("Set up installs and starts Vapor’s local service if needed, then opens Rex."));
        } else if (issue == "providerUnavailable") {
            show(Unavailable, tr("Add a %1 login in Vapor or choose another subscription.")
                              .arg(provider->currentText()));
        } else {
            show(Unavailable, issue == "timeout" ? tr("Vapor timed out. Check the login to try again.")
                                                 : tr("Vapor couldn’t complete the request. Check your version and login."));
            setup->hide();
        }
    }
};

AgentPanel::AgentPanel(QWidget *parent, const QString &executable)
    : QWidget(parent), d(std::make_unique<State>(this, executable)) {}
AgentPanel::~AgentPanel() = default;

bool AgentPanel::eventFilter(QObject *source, QEvent *event)
{
    if (event->type() != QEvent::KeyPress || !d->preview->isVisible())
        return QWidget::eventFilter(source, event);
    const auto key = static_cast<QKeyEvent *>(event);
    if (key->modifiers() & ~Qt::KeypadModifier)
        return false;
    if (source == d->preview) {
        auto scroll = d->preview->verticalScrollBar();
        if (key->key() != Qt::Key_Down || scroll->value() < scroll->maximum())
            return false;
        // Focus the first button, leaving Send and Copy reply for an explicit choice.
        d->back->setFocus(Qt::TabFocusReason);
        return true;
    }
    if (key->key() == Qt::Key_Up) {
        d->preview->setFocus(Qt::BacktabFocusReason);
        return true;
    }
    // Holding Down must not cycle through the buttons into the login selector.
    return key->key() == Qt::Key_Down;
}

void AgentPanel::setContext(const QString &text)
{
    if (d->context == text)
        return;
    d->context = text;
    if (d->phase != State::Checking && d->phase != State::Unavailable && d->phase != State::SettingUp)
        d->edit(false);
}

} // namespace Vapor
