// SPDX-License-Identifier: GPL-3.0-only
document.querySelector('form').onsubmit = async event => {
  event.preventDefault();
  const wrong = document.getElementById('wrong'), field = document.getElementById('password');
  wrong.textContent = '';
  try {
    const answer = await fetch('/login', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: field.value }),
    });
    if (answer.ok) return location.replace('/');
    wrong.textContent = await answer.text();
    field.select();
  } catch { wrong.textContent = 'FusionStitch does not answer.'; }
};
