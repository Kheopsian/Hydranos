// Choose the theme before the stylesheet paints anything. Loaded from the head,
// as a file of its own: the page allows no inline script.
try {
    var _th = localStorage.getItem("hydra_theme");
    if (_th && /^[a-z]+$/.test(_th)) document.documentElement.setAttribute("data-theme", _th);
} catch (e) {}
