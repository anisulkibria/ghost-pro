// The one thing in these pages that needs a script: asking the browser for a
// passkey. Everything else about it is ordinary forms.
(function () {
  if (!window.PublicKeyCredential || !navigator.credentials) return;
  function text(buffer) {
    var s = '';
    new Uint8Array(buffer).forEach(function (b) { s += String.fromCharCode(b); });
    return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  }
  function bytes(s) {
    return Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), function (c) { return c.charCodeAt(0); });
  }
  function plain(s) { return new TextEncoder().encode(s); }

  document.querySelectorAll('[data-passkey-none]').forEach(function (e) { e.hidden = true; });
  document.querySelectorAll('form[data-passkey]').forEach(function (form) {
    var said = form.querySelector('[data-passkey-said]');
    function put(name, value) { form.elements[name].value = value; }
    form.hidden = false;
    form.addEventListener('submit', function (event) {
      event.preventDefault();
      said.hidden = true;
      fetch(form.dataset.passkey, { method: 'POST', credentials: 'same-origin' })
        .then(function (r) { return r.json().then(function (j) { if (!r.ok) throw new Error(j.errors[0].message); return j; }); })
        .then(function (o) {
          if (!o.user) {
            return navigator.credentials.get({ publicKey: { challenge: plain(o.challenge), rpId: o.host, userVerification: 'required', timeout: 120000 } })
              .then(function (c) {
                put('id', text(c.rawId));
                put('client', text(c.response.clientDataJSON));
                put('data', text(c.response.authenticatorData));
                put('signature', text(c.response.signature));
              });
          }
          return navigator.credentials.create({ publicKey: {
            challenge: plain(o.challenge),
            rp: { id: o.host, name: o.platform },
            user: { id: plain(o.user.id), name: o.user.email, displayName: o.user.name },
            pubKeyCredParams: o.algs.map(function (a) { return { type: 'public-key', alg: a }; }),
            excludeCredentials: o.have.map(function (id) { return { type: 'public-key', id: bytes(id) }; }),
            authenticatorSelection: { residentKey: 'required', requireResidentKey: true, userVerification: 'required' },
            attestation: 'none',
            timeout: 120000
          } }).then(function (c) {
            put('id', text(c.rawId));
            put('client', text(c.response.clientDataJSON));
            put('data', text(c.response.getAuthenticatorData()));
            put('key', text(c.response.getPublicKey()));
            put('alg', c.response.getPublicKeyAlgorithm());
          });
        })
        .then(function () { form.submit(); })
        .catch(function (e) {
          said.textContent = e.name === 'NotAllowedError' ? 'Nothing was chosen. Try again when you are ready.'
            : e.name === 'InvalidStateError' ? 'This device has a passkey for this account already.'
            : e.message || 'That did not work.';
          said.hidden = false;
        });
    });
  });
})();
