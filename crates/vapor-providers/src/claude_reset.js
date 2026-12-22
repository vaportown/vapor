// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

(action, selector, expectedEmail, redeemBefore, expectedPlan) => {
  const normalize = (text) => (text || '').replace(/\s+/g, ' ').trim();
  const visible = (el) => {
    const style = getComputedStyle(el);
    const rect = el.getBoundingClientRect();
    return !el.closest('[hidden], [inert]') && style.visibility === 'visible' &&
      style.display !== 'none' && style.opacity !== '0' && rect.width > 0 && rect.height > 0;
  };
  const enabled = (el) => !el.matches(':disabled') && el.getAttribute('aria-disabled') !== 'true';
  const text = (el) => normalize(el.innerText || el.getAttribute('aria-label'));
  const holidayCard = 'cedar-ember-card-use';
  const duplicateCard = 'ce2-use';
  const usageDialogs = [...document.querySelectorAll('[role="dialog"], dialog')].filter(dialog =>
    visible(dialog) && [...dialog.querySelectorAll('[data-testid="settings-nav-row"][aria-current="page"]')]
      .some(row => /(?:^|\s)Usage$/.test(text(row))));
  const usageDialog = usageDialogs.length === 1 ? usageDialogs[0] : null;
  const originMatches = location.origin === 'https://claude.ai';
  const usagePath = ['/settings/usage', '/settings/usage/'].includes(location.pathname);
  const usagePage = originMatches && (usagePath || (location.pathname === '/new' && usageDialog));
  const headings = (usageDialog || document).querySelectorAll('h1, h2, h3, [role="heading"]');
  const hydrated = Boolean(usagePage && document.readyState !== 'loading' &&
    [...headings].some(el => visible(el) && /^(Usage|Plan usage limits)$/i.test(text(el))));
  const headers = [...document.querySelectorAll('[role="menu"] [data-testid="user-menu-header"]')]
    .filter(visible).map(el => text(el));
  const signedInEmail = headers.length === 1 && /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(headers[0]) ? headers[0] : null;
  const hasChallenge = [...document.querySelectorAll('#challenge-running, #cf-challenge-running')].some(visible) ||
    /^(just a moment|attention required)/i.test(document.title);
  const isLoginPage = originMatches && /^\/(login|signin|auth)(\/|$)/.test(location.pathname);

  if (action === 'openAccountMenu') {
    const menus = [...document.querySelectorAll('button[data-testid="user-menu-button"][aria-expanded="false"]')].filter(visible);
    if (!hydrated || hasChallenge || menus.length !== 1) return false;
    menus[0].click();
    return true;
  }

  const confirm = action === 'inspectConfirm' || action === 'confirm';
  const confirmations = [...document.querySelectorAll('[role="alertdialog"], [aria-modal="true"], dialog[open]')]
    .filter(el => el !== usageDialog && visible(el));
  const scope = confirm ? (confirmations.length === 1 ? confirmations[0] : null) : (usageDialog || document);
  const controls = scope && hydrated && !hasChallenge
    ? [...scope.querySelectorAll('button')].filter(el =>
        visible(el) && enabled(el) && text(el).toLowerCase() === 'reset for free')
    : [];
  const candidates = controls.map((el, index) => ({
    text: text(el), selector: String(index), tagName: 'button', testId: el.getAttribute('data-testid'),
  }));
  const planLabels = [...document.querySelectorAll('[data-testid="user-menu-button"] bdi')]
    .map(text).filter(label => /^(Pro|Max|Ultra)( plan)?$/i.test(label));
  const personalPlan = planLabels.length === 1 ? planLabels[0].toLowerCase().split(' ')[0] : null;
  const workspaceSwitch = [...document.querySelectorAll('[role="menuitemradio"], [data-testid*="workspace-switch"], [data-testid*="organization-switch"]')].some(visible);
  if (action === 'inspect') {
    return JSON.stringify({url: location.href, hydrated, usageDialog: Boolean(usageDialog), signedInEmail, personalWorkspace: Boolean(personalPlan) && !workspaceSwitch,
      isLoginPage, isChallengePage: hasChallenge, confirmationOpen: confirmations.length > 0, candidates});
  }
  if (action === 'inspectConfirm') return JSON.stringify(candidates);

  if (!Number.isFinite(redeemBefore) || Date.now() >= redeemBefore * 1000) return false;
  if (!personalPlan || personalPlan !== expectedPlan || workspaceSwitch) return false;
  if (!expectedEmail || signedInEmail?.toLowerCase() !== expectedEmail.trim().toLowerCase()) return false;
  const selected = candidates.filter(candidate => confirm || candidate.testId !== duplicateCard);
  if (selected.length !== 1 || selected[0].selector !== selector) return false;
  if (!confirm && (selected[0].testId === holidayCard) !== (action === 'openHoliday')) return false;
  if (confirm && /\$\d|purchase|buy|payment/i.test(scope.innerText)) return false;
  const el = controls[Number(selector)];
  el.click();
  return true;
}
