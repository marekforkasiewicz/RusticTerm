# Contributing

Bug reports and ideas are welcome as [issues](https://github.com/marekforkasiewicz/RusticTerm/issues),
questions in [discussions](https://github.com/marekforkasiewicz/RusticTerm/discussions).

## Code

1. For anything larger than a small fix, open an issue first, so that you do not
   write something that will not be merged.
2. Build the app as described in the [README](README.md#build).
3. Run the checks before you open a pull request. GitHub runs the same ones on
   Linux and Windows:

   ```sh
   (cd src-tauri && cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked)
   npm ci && npm run lint && npm test
   ```

4. Add a test for what you fix or add, where it is possible.
5. Never commit passwords, keys or real host names, not even in tests.

Code written with AI tools is fine. Read and test it yourself first, and say so
in the pull request.

By contributing you agree that your work is published under the [MIT licence](LICENSE).
