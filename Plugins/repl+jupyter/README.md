# REPL + Jupyter

This plugin provides interactive Csquared execution.

It has two related but distinct goals.

## REPL

The Csquared REPL should support:

- incremental parsing
- incremental type checking
- evaluation
- state persistence
- history
- diagnostics
- cancellation
- multi-line expressions

For example:

    Csquared repl

## Jupyter

A Jupyter kernel would allow Csquared programs to run inside notebooks.

The kernel would need to implement:

- Jupyter messaging
- execution counts
- code execution
- output
- errors
- rich display values
- interruption
- kernel lifecycle

The Jupyter protocol should remain separate from the Csquared evaluator.

Architecture:

    Jupyter
       |
       v
    Csquared kernel adapter
       |
       v
    Csquared evaluator

## Initial milestone

Implement a simple line-oriented Csquared REPL first.

Then build the Jupyter adapter around the same evaluation interface.

## Status

Scaffold only.