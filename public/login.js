translatePage();
const form = document.querySelector('#password-form');
const errorElement = document.querySelector('#password-error');

form.addEventListener('submit', async (event) => {
  event.preventDefault();
  const submit = form.querySelector('button');
  submit.disabled = true;
  errorElement.classList.add('hidden');
  try {
    const response = await fetch('/api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password: form.elements.password.value }),
    });
    if (response.ok) {
      location.assign('/');
      return;
    }
    const data = await response.json().catch(() => ({}));
    throw new Error(translateMessage(data.message) || t('Could not log in'));
  } catch (error) {
    errorElement.textContent = error.message;
    errorElement.classList.remove('hidden');
  } finally {
    submit.disabled = false;
  }
});

document.querySelector('#language').addEventListener('click', () => {
  prefs.set('lang', prefs.get('lang') === 'en' ? 'vi' : 'en');
  location.reload();
});
