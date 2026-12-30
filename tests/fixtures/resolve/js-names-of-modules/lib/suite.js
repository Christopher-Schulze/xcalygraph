module.exports = class Suite_Lazy {
  add() {}
  with(name, build) {
    return build(`${name}`);
  }
};
