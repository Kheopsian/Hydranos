- Calls from this controller to a fleet node now follow a redirect only when it
  stays on the same host, and never from HTTPS to plain HTTP. Any other
  redirect is returned as the answer instead of being followed, so a node's API
  key is only ever sent to the host it was declared for. The "test a node"
  route also refuses a loopback address, like declaring a node does.
