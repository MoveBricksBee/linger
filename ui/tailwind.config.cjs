module.exports = {
  content: ['./components/**/*.tsx', './account-menu.tsx', './session-rail.tsx'],
  important: ':is(.linger-account-menu-root, .linger-preview-rail-root)',
  corePlugins: { preflight: false },
  theme: { extend: { colors: {
    background: 'var(--account-card)', foreground: 'var(--account-text)', ring: 'var(--linger-ui-accent, #258575)',
    card: 'var(--account-card)', 'card-foreground': 'var(--account-text)',
    border: 'var(--account-border)', accent: 'var(--account-hover)',
    'accent-foreground': 'var(--account-text)',
    'muted-foreground': 'var(--account-muted)', destructive: 'var(--account-danger)'
  } } }
};
