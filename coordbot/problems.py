"""Errors shared by both ways to connect (Discord and the coordbot server)."""


class ConnectionProblem(Exception):
    """Could not connect or post. The message is safe to show to the user."""
