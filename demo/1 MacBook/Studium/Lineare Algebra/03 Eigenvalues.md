---
tags: [linear-algebra, lecture]
lecture: 3
---
# Eigenvalues

Eigenvalues decide whether a matrix can be diagonalized. Exam relevant, see [[course]].

- Eigenvalue :: $\lambda \in K$ with $Av = \lambda v$ for some $v \neq 0$ ^g-iv3ltf
- Eigenspace of $\lambda$ >> $E_\lambda = \ker(A - \lambda I)$ ^g-6idbu8
- Characteristic polynomial >> $\chi_A(t) = \det(tI - A)$ ^g-y3lxhd
- The eigenvalues of $A$ are the {{roots of $\chi_A$}}. ^g-4n0txx
- Algebraic multiplicity ;; multiplicity of $\lambda$ as a root of $\chi_A$ ^g-h35h7z
- Geometric multiplicity ;; $\dim E_\lambda$
- geometric multiplicity {{$\le$}} algebraic multiplicity ^g-oqr8yk

## Diagonalization

- $A$ is diagonalizable >>> ^g-rw1mat
  - $\chi_A$ splits into linear factors
  - geometric equals algebraic multiplicity for every eigenvalue
- Eigenvectors to distinct eigenvalues are {{linearly independent}}. ^g-8u4q5t
- Spectral theorem >> Every real symmetric matrix is orthogonally diagonalizable ^g-bxdi5t
- Trace of $A$ >> Sum of the eigenvalues with algebraic multiplicity ^g-6kqxyg
- $\det A$ >> Product of the eigenvalues with algebraic multiplicity ^g-p5pdp9
- Diagonalize $A$ >>1. ^g-0jmkd1
  - Compute $\chi_A$ and its roots
  - Compute a basis of each eigenspace
  - Put the eigenvectors as columns into $S$, then $S^{-1} A S = D$
