// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Says what Claude's settings show. With `row`, it presses the button in the row that has
// exactly those words. What the words mean is decided outside, where recorded pages test it.
(row) => {
  const words = (el) => (el.innerText || '').replace(/\s+/g, ' ').trim();
  const shown = (el) => {
    const box = el.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(el).visibility === 'visible';
  };
  const dialogs = [...document.querySelectorAll('[role="dialog"], [role="alertdialog"], dialog[open]')]
    .filter(shown);
  // The settings lie over a conversation, and none of its words leave the page.
  const settings = dialogs.find((el) => /^Settings\b/.test(words(el))) ||
    (/^\/settings\b/.test(location.pathname) ? document.querySelector('main') : null);
  // A row of the list says when its reset expires. The card above the list says "use by".
  const around = (button) => {
    let el = button;
    while (el !== settings && !/\b(Expires|use by)\b/.test(words(el))) el = el.parentElement;
    return words(el).slice(0, 500);
  };
  const buttons = settings ? [...settings.querySelectorAll('button')].filter((el) =>
    shown(el) && !el.matches(':disabled, [aria-disabled="true"]') && words(el) === 'Reset for free') : [];
  if (row) {
    const button = location.origin === 'https://claude.ai' && buttons.find((el) => around(el) === row);
    if (button) button.click();
    return Boolean(button);
  }
  return JSON.stringify({
    url: location.origin + location.pathname,
    title: document.title,
    loaded: Boolean((document.body?.innerText || '').trim()),
    text: settings ? words(settings).slice(0, 8000) : '',
    rows: buttons.map(around),
    dialogs: dialogs.filter((el) => !settings || !(el.contains(settings) || settings.contains(el)))
      .map((el) => words(el).slice(0, 500)),
  });
}
