'use strict';

const {products} = require('../../src-tauri/src/client_catalog.json');

module.exports = function sessionClients() {
  return products.filter(product => product.sessionPicker)
    .sort((left, right) => left.sessionPicker.order - right.sessionPicker.order)
    .map(product => {
      const integrated = product.variants.filter(variant => variant.engine);
      const selected = integrated[0];
      return {id:product.id, name:product.sessionPicker.name, vendor:product.sessionPicker.vendor,
        engines:integrated.map(variant => variant.engine), defaultEngine:selected.engine,
        defaultVariant:selected.id, defaultKind:selected.kind};
    });
};
