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
    const text = words(el), label = words(button);
    if (text.length > 500 || !text.endsWith(label)) return ''; // Never cut off a price.
    // A clipped span can run into the label without a space in innerText.
    const tail = button.lastElementChild && words(button.lastElementChild);
    if (tail && label === 'Reset for free' + tail) {
      return text.slice(0, -tail.length) + ' ' + tail;
    }
    return text;
  };
  // Rust checks the entire row, including any words after "free".
  const text = settings ? words(settings) : '';
  const limited = /can['’]t be used while you['’]re at your [^.]*limit/i.test(text);
  const buttons = settings ? [...settings.querySelectorAll('button')].filter((el) =>
    shown(el) && words(el).startsWith('Reset for free')) : [];
  const enabled = buttons.filter((el) => !el.matches(':disabled, [aria-disabled="true"]'));
  if (row) {
    const button = location.origin === 'https://claude.ai' && !limited && enabled.find((el) => around(el) === row);
    if (button) button.click();
    return Boolean(button);
  }
  return JSON.stringify({
    url: location.origin + location.pathname,
    title: document.title,
    loaded: Boolean((document.body?.innerText || '').trim()),
    text: text.slice(0, 8000),
    disabled: buttons.length > enabled.length,
    rows: enabled.map(around).filter(Boolean),
    dialogs: dialogs.filter((el) => !settings || !(el.contains(settings) || settings.contains(el)))
      .map((el) => words(el).slice(0, 500)),
  });
}
