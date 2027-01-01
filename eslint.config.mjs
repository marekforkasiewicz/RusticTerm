import js from '@eslint/js';
import globals from 'globals';

export default [
  { ignores: ['frontend/vendor/**', 'src-tauri/**'] },
  {
    files: ['frontend/**/*.{js,mjs}'],
    ...js.configs.recommended,
    languageOptions: {
      ecmaVersion: 2023,
      sourceType: 'module',
      globals: { ...globals.browser },
    },
    rules: {
      ...js.configs.recommended.rules,
      // `catch (_) {}` marks failures that are ignored on purpose.
      'no-empty': ['error', { allowEmptyCatch: true }],
      'no-unused-vars': ['error', { argsIgnorePattern: '^_', caughtErrorsIgnorePattern: '^_' }],
      eqeqeq: ['error', 'always', { null: 'ignore' }],
      'no-implied-eval': 'error',
      'no-eval': 'error',
      'no-new-func': 'error',
    },
  },
  {
    files: ['frontend/**/*.test.mjs'],
    languageOptions: { globals: { ...globals.node } },
  },
];
