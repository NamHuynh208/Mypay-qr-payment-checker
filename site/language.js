// Links to the same page in the other language. Both languages use the same file names.
(() => {
  const vietnamese = document.documentElement.lang === 'vi';
  const link = document.createElement('a');
  link.className = 'language';
  link.lang = vietnamese ? 'en' : 'vi';
  link.textContent = vietnamese ? 'English' : 'Tiếng Việt';
  link.href = `../${link.lang}/${location.pathname.split('/').pop() || 'index.html'}`;
  document.querySelector('.right-buttons').prepend(link);
})();
