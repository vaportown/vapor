// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#include "AgentPanel.h"
#include <QApplication>

int main(int argc, char **argv)
{
    QApplication app(argc, argv);
    Vapor::AgentPanel panel;
    panel.setWindowTitle("Ask about a clip");
    panel.setContext("Scene 3, take 2\n00:12 We could move the interview outside.");
    panel.resize(360, 480);
    panel.show();
    return app.exec();
}
