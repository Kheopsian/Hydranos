- The cross-origin check on cookie writes now also compares the scheme when the
  deployment's is known (the proxy's `X-Forwarded-Proto`, or the scheme of
  `public_url` for a request sent to that authority). With no scheme known it
  behaves as before. Host names are compared in lower case without a trailing
  dot or a default port.
