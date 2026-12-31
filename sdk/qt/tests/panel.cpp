// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

#include "AgentPanel.h"
#include <QComboBox>
#include <QLabel>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QScrollBar>
#include <QTemporaryDir>
#include <QtTest>

class PanelTest : public QObject {
    Q_OBJECT
    QTemporaryDir dir;
    QString program = dir.filePath("fake vapor");
    std::unique_ptr<Vapor::AgentPanel> panel;
    QPlainTextEdit *editor, *preview;

    void mode(const char *name) {
        QFile file(dir.filePath("mode"));
        QVERIFY(file.open(QIODevice::WriteOnly));
        file.write(name);
    }
    QByteArray events() {
        QFile file(dir.filePath("events"));
        return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray();
    }
    QPushButton *button(const QString &name) {
        for (auto button : panel->findChildren<QPushButton *>())
            if (button->isVisible() && button->text() == name)
                return button;
        return nullptr;
    }
    void click(const QString &name) {
        QTRY_VERIFY(button(name) && button(name)->isEnabled());
        button(name)->click();
    }
    void arrow(Qt::Key key, QWidget *to, Qt::KeyboardModifiers modifiers = {}) {
        auto from = panel->focusWidget();
        QVERIFY(from && to);
        QTest::keyClick(from, key, modifiers);
        QCOMPARE(panel->focusWidget(), to);
    }
    void open(int width = 340) {
        panel = std::make_unique<Vapor::AgentPanel>(nullptr, program);
        panel->resize(width, 420);
        panel->show();
        for (auto field : panel->findChildren<QPlainTextEdit *>()) {
            if (field->isReadOnly()) preview = field;
            else editor = field;
        }
        panel->setContext("Scene 3, take 1");
        editor->setPlainText("What should I cut to?");
    }
    void capture(const QString &name) {
        const auto path = qEnvironmentVariable("PANEL_TEST_IMAGES");
        if (!path.isEmpty())
            QVERIFY(panel->grab().save(path + "/" + name + ".png"));
    }

private slots:
    void initTestCase() {
        // The process under test can execute only the fixture in this folder.
        QVERIFY(dir.isValid());
        QVERIFY(QFile::copy(QFINDTESTDATA("fixture.py"), program));
        QVERIFY(QFile::copy(QFINDTESTDATA("agent-v1.json"), dir.filePath("agent-v1.json")));
        QVERIFY(QFile::setPermissions(program, QFileDevice::ReadOwner | QFileDevice::ExeOwner));
        for (auto key : QProcessEnvironment::systemEnvironment().keys())
            if (key.startsWith("VAPOR_"))
                qunsetenv(key.toLocal8Bit());
        qputenv("HOST_PRIVATE_TEXT", "fixture");
    }
    void init() {
        QFile::remove(dir.filePath("events"));
        mode("ready");
    }
    void cleanup() { panel.reset(); }

    void review_data() {
        QTest::addColumn<int>("width");
        QTest::newRow("sidebar") << 288;
        QTest::newRow("wide") << 640;
    }

    void review() {
        QFETCH(int, width);
        open(width);
        QSignalSpy replies(panel.get(), &Vapor::AgentPanel::replyReady);
        QTRY_VERIFY(button("Review") && button("Review")->isEnabled());
        QCOMPARE(events(), QByteArray("check codex\n"));
        capture(QString::number(width) + "-draft");
        const auto reviewAt = button("Review")->geometry().center();
        click("Review");
        QTRY_VERIFY(button("Send") && !button("Send")->geometry().contains(reviewAt));
        QCOMPARE(preview->toPlainText(), QString("Scene 3, take 1\n\nWhat should I cut to?"));
        QCOMPARE(events(), QByteArray("check codex\n"));
        capture(QString::number(width) + "-review");
        panel->setContext("Take 2");
        QVERIFY(!button("Send"));
        QVERIFY(editor->isVisible());
        panel->findChild<QComboBox *>()->setCurrentIndex(1);
        click("Review");
        click("Send");
        QTRY_COMPARE(replies.size(), 1);
        QCOMPARE(preview->toPlainText(), QString("<b>Use the wide shot.</b>"));
        QCOMPARE(events().count("check claude"), 2);
        QVERIFY(events().contains("Take 2"));
        QVERIFY(!events().contains("Scene 3"));
        QCOMPARE(events().count("What should I cut to?"), 1);
        capture(QString::number(width) + "-reply");
        QCOMPARE(panel->width(), width);
        for (auto item : panel->findChildren<QPushButton *>()) {
            if (item->isVisible()) {
                QVERIFY(panel->rect().contains(item->geometry()));
                QVERIFY(item->width() >= item->sizeHint().width());
            }
        }
        click("Edit question");
        QCOMPARE(editor->toPlainText(), QString("What should I cut to?"));
        editor->setPlainText(QString(130 * 1024, 'a'));
        QVERIFY(!button("Review")->isEnabled());
    }
    void readerArrows_data() { review_data(); }
    // [screen.widths]
    void readerArrows() {
        QFETCH(int, width);
        open(width);
        const auto question = QString("Which take should I keep?\n").repeated(80);
        editor->setPlainText(question);
        click("Review");
        QTRY_VERIFY(preview->hasFocus());
        auto scroll = preview->verticalScrollBar();
        QVERIFY(scroll->maximum() > 0);
        arrow(Qt::Key_Down, preview);
        QVERIFY(scroll->value() > 0);
        arrow(Qt::Key_Up, preview);
        QCOMPARE(scroll->value(), 0);
        arrow(Qt::Key_Up, preview);
        scroll->setValue(scroll->maximum());
        arrow(Qt::Key_Down, preview, Qt::ShiftModifier);
        scroll->setValue(scroll->maximum());
        arrow(Qt::Key_Down, button("Back"));
        arrow(Qt::Key_Down, button("Back"));
        arrow(Qt::Key_Up, preview);
        QCOMPARE(scroll->value(), scroll->maximum());
        arrow(Qt::Key_Down, button("Back"), Qt::KeypadModifier);
        arrow(Qt::Key_Right, button("Send"));
        arrow(Qt::Key_Up, preview);
        QCOMPARE(events(), QByteArray("check codex\n"));

        click("Send");
        QTRY_VERIFY(button("Edit question"));
        QCOMPARE(scroll->maximum(), 0);
        arrow(Qt::Key_Up, preview);
        arrow(Qt::Key_Down, button("Edit question"));
        arrow(Qt::Key_Up, preview);
        QVERIFY(button("Copy reply"));
        click("Edit question");
        QCOMPARE(editor->toPlainText(), question);
        arrow(Qt::Key_Down, editor);
    }
    void setup() {
        mode("offline");
        open(288);
        QTRY_VERIFY(button("Set up in Rex"));
        capture("setup");
        QCOMPARE(events(), QByteArray("check codex\n"));
        click("Set up in Rex");
        QTRY_VERIFY(events().endsWith("setup\n"));
        mode("ready");
        click("Check");
        click("Review");
        click("Back");
        QCOMPARE(events(), QByteArray("check codex\nsetup\ncheck codex\n"));
        QCOMPARE(editor->toPlainText(), QString("What should I cut to?"));
    }
    void stopWaitingForSetup() {
        mode("offline");
        open(288);
        QTRY_VERIFY(button("Set up in Rex"));
        mode("delayed");
        click("Set up in Rex");
        QTRY_VERIFY(events().endsWith("setup\n"));
        QVERIFY(!button("Cancel"));
        click("Stop waiting");
        QTRY_VERIFY(events().endsWith("finished\n"));
        QCOMPARE(events(), QByteArray("check codex\nsetup\nfinished\n"));
        QVERIFY(!button("Set up in Rex"));
        QVERIFY(!button("Review")->isEnabled());
        mode("ready");
        click("Check");
        click("Review");
        QVERIFY(preview->toPlainText().contains("What should I cut to?"));
    }
    void reject() {
        open();
        for (auto bad : {"wrong", "old", "oversize"}) {
            click("Review");
            mode(bad);
            click("Send");
            QTRY_VERIFY(button("Review") && !button("Review")->isEnabled());
            QCOMPARE(events().count("What should I cut to?"), 0);
            mode("ready");
            click("Check");
        }
    }
    void lostReply() {
        open();
        click("Review");
        mode("lost");
        QSignalSpy replies(panel.get(), &Vapor::AgentPanel::replyReady);
        click("Send");
        QTRY_VERIFY(button("Review") && !button("Review")->isEnabled());
        QCOMPARE(events().count("What should I cut to?"), 1);
        QVERIFY(replies.isEmpty());
    }
    void interrupt() {
        open();
        mode("wait");
        QSignalSpy replies(panel.get(), &Vapor::AgentPanel::replyReady);
        for (int i = 1; i <= 3; ++i) {
            click("Review");
            click("Send");
            QTRY_COMPARE(events().count("What should I cut to?"), i);
            arrow(Qt::Key_Down, button("Cancel"));
            arrow(Qt::Key_Up, preview);
            QCOMPARE(events().count("cancelled"), i - 1);
            if (i == 1) click("Cancel");
            if (i == 2) panel->setContext("Scene 4");
            if (i == 3) panel.reset();
            QTRY_COMPARE(events().count("cancelled"), i);
            QVERIFY(replies.isEmpty());
        }
    }
    void scoped() {
        qputenv("VAPOR_SESSION_ID", "fixture");
        open();
        qunsetenv("VAPOR_SESSION_ID");
        QVERIFY(!button("Set up in Rex"));
        QVERIFY(button("Review") && !button("Review")->isEnabled());
        QVERIFY(events().isEmpty());
    }
};

QTEST_MAIN(PanelTest)
#include "panel.moc"
